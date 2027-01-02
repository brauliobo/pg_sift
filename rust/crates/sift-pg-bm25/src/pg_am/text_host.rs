//! Port of `postgres/rt/text_host.c` to Rust (`sift-pg-bm25::pg_am::text_host`).

use super::requests_build_types::MetaPageHead;
use super::{SiftOptionsHead, bm25_c_exports, bm25_req_exports, sift_index_options};
use crate::SiftSegEntry;
use crate::bm25::{sift_cache_tick, sift_mem_budget_bytes};
use crate::index_access::requests::BuildInfoRows;
use crate::index_access::safe_requests::{CountVisit, Limit, TestSetting};
#[cfg(feature = "testing")]
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicBool, AtomicU64};
use core::sync::atomic::{AtomicI32, Ordering};
use sift_abi::engine::SiftTidBridgeSB;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_bm25::{SIFT_MAX_TERM_BYTES, SIFT_PAGEMASK_WORDS};
use sift_host::SiftError;
use sift_host::pg_consts::{ERRCODE_FEATURE_NOT_SUPPORTED, pg_sqlstate};
use sift_pg_base::abi::consts::MCXT_ALLOC_HUGE;
use sift_pg_base::abi::engine::CSiftDirSnapshot;
use sift_pg_base::cstr::cstr_lossy;
use sift_pg_base::guard::{opt_slice, opt_slice_mut, write_error};
use sift_pg_base::pg::{externs, pg_try_eb, server};
use sift_pg_sys::pg;

const MCXT_ALLOC_ZERO: c_int = 0x04;
const PG_SQL_ASCII: c_int = 0;
const PG_UTF8: c_int = 6;

const WBUF_LEN: usize = SIFT_MAX_TERM_BYTES + 1;
const SIFT_GROUPED_MIN_DF: i32 = 8192;
const SIFT_MAX_LEAVES: i64 = 64;
const SIFT_PLAN_MAX_EXPANSIONS: i64 = 256;
const RANK_BATCH_MAX_LEAVES: i64 = 4;
const RANK_BATCH_MAX_UNITS: i64 = 65536;
const ALLOCSET_SMALL_MINSIZE: usize = 0;
const ALLOCSET_SMALL_INITSIZE: usize = 1024;
const ALLOCSET_SMALL_MAXSIZE: usize = 8 * 1024;
const ALLOCSET_DEFAULT_MINSIZE: usize = 0;
const ALLOCSET_DEFAULT_INITSIZE: usize = 8 * 1024;
const ALLOCSET_DEFAULT_MAXSIZE: usize = 8 * 1024 * 1024;

#[unsafe(no_mangle)]
pub static sift_grouped_min_df: AtomicI32 = AtomicI32::new(SIFT_GROUPED_MIN_DF);
#[unsafe(no_mangle)]
pub static sift_prefix_gather_kb: AtomicI32 = AtomicI32::new(131072);
#[unsafe(no_mangle)]
pub static sift_docdir_min_sb: AtomicI32 = AtomicI32::new(128);

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_dict_max: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_blob_max: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_segfmt: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_dead_windows: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_rank_mode: AtomicI32 = AtomicI32::new(-1);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_run_docs: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_fanin: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_segment_postings: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_pool_blocks: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_range_bytes: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_block_tf_check: AtomicBool = AtomicBool::new(true);
#[cfg(feature = "testing")]
thread_local! {
    pub(crate) static TEST_MERGE_TERM: Cell<Option<extern "C" fn(u32, u64)>> = const { Cell::new(None) };
}
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_semi_cache_hits: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_segcache_stats: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_docdir_stats: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_range_pieces: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_build_worker_postings: AtomicI32 = AtomicI32::new(0);

unsafe extern "C" {
    fn sift_pg_capture_error(err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_raise_status(frame: *mut c_void, st: SiftStatus, err: *const SiftErrBuf) -> !;
    fn sift_guard(cb: unsafe extern "C" fn(*mut c_void), arg: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_host_limit_get(name: *const c_char, def: i64) -> i64;
    fn sift_options_stemmer(opts: *const SiftOptionsHead) -> *const c_char;
    fn sift_options_fields(opts: *const SiftOptionsHead) -> *const c_char;
    fn sift_sw_write_spool32(sw: *mut c_void, spool: *mut c_void);
    fn sift_cache_limit_bytes() -> usize;
    static sift_max_expansions: c_int;
    #[cfg(feature = "testing")]
    static sift_cache_stress: bool;
    #[cfg(feature = "testing")]
    static sift_test_count_gate: bool;
    #[cfg(feature = "testing")]
    static sift_test_no_heap_positions: bool;
    #[cfg(feature = "testing")]
    static sift_test_fail_merge: c_int;
    #[cfg(feature = "testing")]
    static sift_test_fail_who: c_int;
    #[cfg(feature = "testing")]
    static sift_test_create_format1: bool;
    #[cfg(feature = "testing")]
    static sift_test_page_text: c_int;
    #[cfg(feature = "testing")]
    fn sift_test_bm25_spool_wait();
    #[cfg(feature = "testing")]
    fn sift_test_wait_inval(key: c_int);
    #[cfg(feature = "have-lz4")]
    fn LZ4_compressBound(input_size: c_int) -> c_int;
    #[cfg(feature = "have-lz4")]
    fn LZ4_compress_default(src: *const c_char, dst: *mut c_char, src_size: c_int, dst_capacity: c_int) -> c_int;
    #[cfg(feature = "have-lz4")]
    fn LZ4_decompress_safe(src: *const c_char, dst: *mut c_char, compressed_size: c_int, dst_capacity: c_int) -> c_int;
    #[cfg(feature = "have-lz4")]
    fn LZ4_versionString() -> *const c_char;
    #[cfg(feature = "have-zstd")]
    fn ZSTD_versionString() -> *const c_char;
}

unsafe extern "C-unwind" fn bm25_regex_free(arg: *mut c_void) {
    // SAFETY: `arg` is a live `pg_regex_t` registered on a PG memory context reset callback.
    unsafe { pg::pg_regfree(arg.cast()) };
}

#[inline]
fn raise_error(err: SiftError) -> ! {
    let mut eb = SiftErrBuf::default();
    // SAFETY: `eb` is a writable `SiftErrBuf`; `sift_pg_raise_status` never returns.
    unsafe {
        let st = write_error(&mut eb, &err);
        sift_pg_raise_status(ptr::null_mut(), st, &raw const eb)
    }
}

#[inline]
fn raise_error_with_rel(rel: *mut HostRel, err: SiftError) -> ! {
    #[repr(C)]
    struct Frame {
        prev: *mut c_void,
        caller_cx: *mut c_void,
        rel: *mut HostRel,
    }
    let mut eb = SiftErrBuf::default();
    let mut frame = Frame { prev: ptr::null_mut(), caller_cx: ptr::null_mut(), rel };
    // SAFETY: `eb` is writable; `sift_pg_raise_status` reads `frame.rel` and never returns.
    unsafe {
        let st = write_error(&mut eb, &err);
        sift_pg_raise_status((&raw mut frame).cast(), st, &raw const eb)
    }
}

#[inline]
fn limit_or(name: &CStr, def: i64) -> i64 {
    // SAFETY: `sift_host_limit_get` reads static limit tables without throwing.
    unsafe { sift_host_limit_get(name.as_ptr(), def) }
}

#[inline]
fn dict_or_blob_max(fmt64: bool, is_blob: bool) -> u64 {
    #[cfg(feature = "testing")]
    {
        let ov = if is_blob {
            sift_test_blob_max.load(Ordering::Relaxed)
        } else {
            sift_test_dict_max.load(Ordering::Relaxed)
        };
        if ov > 0 {
            return ov as u64;
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = is_blob;
    if fmt64 { 256u64 << 30 } else { u64::from(u32::MAX) }
}

#[cfg(feature = "testing")]
fn visit_bm25_named(phase: &[u8], resource: &[u8]) {
    let (phases, resources) = (sift_pg_base::pg::bounds::phases(), sift_pg_base::pg::bounds::resources());
    for (i, res) in resources.iter().enumerate() {
        let Some(rid) = res.id.get().map(CStr::to_bytes) else { continue };
        if rid != resource {
            continue;
        }
        let Some(p) = phases.get(res.phase as usize).and_then(|p| p.id.get()).map(CStr::to_bytes) else { continue };
        if p == phase && i < 4096 {
            // SAFETY: Single-backend visit counter array.
            unsafe {
                sift_pg_base::pg::bounds::sift_backend_visits[i] =
                    sift_pg_base::pg::bounds::sift_backend_visits[i].wrapping_add(1);
            }
            return;
        }
    }
}

#[cfg(feature = "testing")]
const LIMIT_VISIT_SPECS: [(&[u8], &[u8]); 13] = [
    (b"bm25.rank.stream", b"window_scores_visits"),
    (b"bm25.rank.stream", b"stream_scores_visits"),
    (b"bm25.rank.stream", b"window_seek_visits"),
    (b"bm25.rank.stream", b"expand_bounds_visits"),
    (b"bm25.rank.stream", b"post_window_seek_visits"),
    (b"bm25.rank.stream", b"post_open_stream_visits"),
    (b"bm25.rank.stream", b"post_bounds_visits"),
    (b"bm25.rank.stream", b"rank_units_streamed_visits"),
    (b"bm25.rank.stream", b"unit_stream_batch_visits"),
    (b"bm25.build.partition", b"run_finish_visits"),
    (b"bm25.merge.choose", b"immutables_visits"),
    (b"bm25.merge.choose", b"merge_replace_visits"),
    (b"bm25.merge.choose", b"merge_pick_visits"),
];

#[cfg(feature = "testing")]
const RES_VISIT_SPECS: [(&[u8], &[u8]); 16] = [
    (b"bm25.unique.probe", b"seen_generations_visits"),
    (b"bm25.unique.probe", b"candidates_visits"),
    (b"bm25.build.partition", b"ranges_write_visits"),
    (b"bm25.facet.reduce", b"facet_results_visits"),
    (b"bm25.facet.reduce", b"count_forward_visits"),
    (b"bm25.facet.reduce", b"count_dict_visits"),
    (b"bm25.facet.reduce", b"open_streams_visits"),
    (b"bm25.facet.reduce", b"flush_counts_visits"),
    (b"bm25.facet.reduce", b"read_buffer_visits"),
    (b"bm25.facet.reduce", b"facet_buffer_count_visits"),
    (b"bm25.facet.reduce", b"load_pending_visits"),
    (b"bm25.facet.reduce", b"begin_sort_visits"),
    (b"bm25.facet.reduce", b"facet_begin_visits"),
    (b"bm25.facet.reduce", b"fold_visits"),
    (b"bm25.facet.reduce", b"facet_finish_visits"),
    (b"bm25.build.partition", b"write_terms_visits"),
];

bm25_c_exports! {
    bm25_raise(st: SiftStatus, err: *const SiftErrBuf) -> ! => sift_pg_raise_status(ptr::null_mut(), st, err);
    sift_codec_corrupt(what: *const c_char) -> ! => {
        let msg = format!("sift: corrupt posting data: {}", cstr_lossy(what));
        raise_error(SiftError::corrupt_data(msg))
    };
    r3_capture_err(err: *mut SiftErrBuf) -> SiftStatus => sift_pg_capture_error(err);
    sift_bm25_raise_err(st: SiftStatus, err: *const SiftErrBuf) -> ! => sift_pg_raise_status(ptr::null_mut(), st, err);
    rs_register_drop_handle(mcxt: *mut HostMemCtx, p: *mut c_void, drop_fn: sift_pg_base::callback::HostCallback) -> *mut c_void => {
        server::sift_rs_own(mcxt, p, drop_fn).cast()
    };
    rs_register_drop(mcxt: *mut HostMemCtx, p: *mut c_void, drop_fn: sift_pg_base::callback::HostCallback) -> () => {
        let _ = server::sift_rs_own(mcxt, p, drop_fn);
    };
    rs_drop_handle_now(handle: *mut c_void) -> () => externs::sift_rs_owned_drop(handle.cast());
    sift_bm25_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus => sift_host_check_interrupts(err);
    bm25_budget_check(bytes: usize, kb: c_int, what: *const c_char, setting: *const c_char, hint: *const c_char) -> () => {
        if bytes > (kb as usize) * 1024 {
            let need_kb = (bytes + 1023) / 1024;
            let set_s = cstr_lossy(setting);
            let h = if hint.is_null() {
                format!("Raise {set_s}.")
            } else {
                format!("Raise {set_s}, or {}.", cstr_lossy(hint))
            };
            raise_error(SiftError::limit(
                format!("{} needs {need_kb} kB, more than {set_s} ({kb} kB)", cstr_lossy(what)),
                h,
            ));
        }
    };
    sift_bm25_host_try(cb: unsafe extern "C" fn(*mut c_void), ctx: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus => {
        sift_guard(cb, ctx, err)
    };
    sift_bm25_mcxt_create(cx: *mut HostMemCtx, name: *const c_char, small: bool, out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let (min, init, max) = if small {
                (ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, ALLOCSET_SMALL_MAXSIZE)
            } else {
                (ALLOCSET_DEFAULT_MINSIZE, ALLOCSET_DEFAULT_INITSIZE, ALLOCSET_DEFAULT_MAXSIZE)
            };
            *out = pg::AllocSetContextCreateInternal(cx.cast(), name, min, init, max).cast();
        })
    };
    sift_bm25_alloc(cx: *mut HostMemCtx, bytes: usize, zero: bool, huge: bool, out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let ctx = if cx.is_null() { externs::CurrentMemoryContext } else { cx };
            *out = if huge {
                externs::MemoryContextAllocExtended(ctx, bytes, MCXT_ALLOC_HUGE | if zero { MCXT_ALLOC_ZERO } else { 0 }).cast()
            } else if zero {
                pg::MemoryContextAllocZero(ctx.cast(), bytes)
            } else {
                pg::MemoryContextAlloc(ctx.cast(), bytes)
            };
        })
    };
    sift_bm25_alloc_aligned(cx: *mut HostMemCtx, bytes: usize, align: usize, zero: bool, out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let ctx = if cx.is_null() { externs::CurrentMemoryContext } else { cx };
            *out = server::MemoryContextAllocAligned(ctx, bytes, align, if zero { MCXT_ALLOC_ZERO } else { 0 }).cast();
        })
    };
    sift_bm25_repalloc(p: *mut c_void, bytes: usize, huge: bool, out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            *out = if huge { pg::repalloc_huge(p, bytes) } else { pg::repalloc(p, bytes) };
        })
    };
    sift_host_postings_limit(live: usize, bytes: usize, limit: usize, err: *mut SiftErrBuf) -> SiftStatus => {
        let e = SiftError::host_sqlstate(
            pg_sqlstate(b"53000"),
            "maintenance_work_mem is too low for the sift build postings",
        )
        .with_detail(format!("The participant holds {live} bytes and needs another {bytes} of its {limit} bytes."))
        .with_hint("Raise maintenance_work_mem.");
        write_error(&mut *err, &e)
    };
    sift_host_memory_sample(err: *mut SiftErrBuf) -> SiftStatus => {
        #[cfg(feature = "testing")]
        {
            match crate::planner_maintenance::exports_plan::mem_sample() {
                Ok(()) => SiftStatus::Ok,
                Err(e) => write_error(&mut *err, &e),
            }
        }
        #[cfg(not(feature = "testing"))]
        {
            let _ = err;
            SiftStatus::Ok
        }
    };
    sift_bm25_pg_float(arg_f0: f64, arg_p0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            pg::float_to_shortest_decimal_buf(arg_f0 as f32, arg_p0.cast());
        })
    };
    sift_bm25_pg_regex(
        arg_i0: i64, arg_i1: *mut i64, arg_p0: *mut c_void, arg_p1: *mut *mut c_void,
        arg_i2: *mut i64, arg_b1: *mut bool, arg_p2: *mut c_void, arg_u0: u64,
        arg_b0: *mut bool, arg_i3: *mut i64, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let sub = arg_i0 as c_int;
            if sub == 0 || sub == 2 {
                let mut wstack = [0 as pg::pg_wchar; WBUF_LEN];
                let len = *arg_i1 as c_int;
                let w = if (len as usize) < WBUF_LEN {
                    wstack.as_mut_ptr()
                } else {
                    pg::palloc(((len as usize) + 1) * size_of::<pg::pg_wchar>()).cast::<pg::pg_wchar>()
                };
                let src = if sub == 0 { arg_p0 } else { *arg_p1 };
                let wl = pg::pg_mb2wchar_with_len(src.cast(), w, len);
                let mut re = if sub == 0 {
                    pg::palloc0(size_of::<pg::pg_regex_t>()).cast::<pg::pg_regex_t>()
                } else {
                    arg_p0.cast::<pg::pg_regex_t>()
                };
                let rc = if sub == 0 {
                    pg::pg_regcomp(re, w, wl as usize, (pg::REG_ADVANCED | pg::REG_NOSUB) as c_int, pg::C_COLLATION_OID)
                } else {
                    pg::pg_regexec(re, w, wl as usize, 0, ptr::null_mut(), 0, ptr::null_mut(), 0)
                };
                if w != wstack.as_mut_ptr() {
                    pg::pfree(w.cast());
                }
                *arg_i2 = if rc == pg::REG_OKAY as c_int { 0 } else if rc == pg::REG_NOMATCH as c_int { 1 } else { 2 };
                if sub == 0 {
                    *arg_b1 = ((*re).re_info & (pg::REG_UBACKREF as i64)) != 0;
                    if rc != pg::REG_OKAY as c_int {
                        pg::pg_regerror(rc, re, arg_p2.cast(), arg_u0 as usize);
                        pg::pfree(re.cast());
                        re = ptr::null_mut();
                    }
                    *arg_p1 = re.cast();
                } else if rc != pg::REG_OKAY as c_int && rc != pg::REG_NOMATCH as c_int {
                    pg::pg_regerror(rc, re, arg_p2.cast(), arg_u0 as usize);
                }
            } else if sub == 1 {
                let mut w: *mut pg::pg_wchar = ptr::null_mut();
                let mut n: usize = 0;
                let rc = pg::pg_regprefix(arg_p0.cast(), &raw mut w, &raw mut n);
                let ok = rc == pg::REG_PREFIX as c_int || rc == pg::REG_EXACT as c_int;
                *arg_b0 = ok;
                if ok {
                    let max_len = pg::pg_database_encoding_max_length() as usize;
                    let buf = pg::palloc(n.saturating_mul(max_len).saturating_add(1)).cast::<c_char>();
                    let mlen = pg::pg_wchar2mb_with_len(w, buf, n as c_int);
                    pg::pfree(w.cast());
                    *arg_p1 = buf.cast();
                    *arg_i2 = i64::from(mlen);
                    *arg_i3 = i64::from(if (mlen as usize) > SIFT_MAX_TERM_BYTES {
                        pg::pg_mbcliplen(buf, mlen, SIFT_MAX_TERM_BYTES as c_int)
                    } else {
                        mlen
                    });
                    *arg_b0 = true;
                }
            } else if sub == 3 {
                pg::pg_regfree(arg_p0.cast());
                pg::pfree(arg_p0);
            } else if sub == 4 {
                let cb = pg::MemoryContextAlloc(externs::CurrentMemoryContext.cast(), size_of::<pg::MemoryContextCallback>())
                    .cast::<pg::MemoryContextCallback>();
                (*cb).func = Some(bm25_regex_free);
                (*cb).arg = arg_p0;
                pg::MemoryContextRegisterResetCallback(externs::CurrentMemoryContext.cast(), cb);
            }
        })
    };
    sift_bm25_pg_encoding(
        arg_i0: i64, arg_b0: *mut bool, arg_p0: *mut c_void, arg_p2: *mut *mut c_void,
        arg_p1: *mut *mut c_void, arg_i1: *mut i64, arg_i2: *mut i64, arg_b1: *mut bool,
        arg_b2: *mut bool, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        let sub = arg_i0 as c_int;
        if sub == 4 {
            let enc = pg::GetDatabaseEncoding();
            if enc != PG_UTF8 && enc != PG_SQL_ASCII {
                let e = SiftError::host_sqlstate(
                    ERRCODE_FEATURE_NOT_SUPPORTED,
                    format!("sift requires a UTF8 or SQL_ASCII database, not {}", cstr_lossy(pg::GetDatabaseEncodingName())),
                )
                .with_hint("Create a database with ENCODING 'UTF8' and restore the data into it.");
                return write_error(&mut *err, &e);
            }
            *arg_b0 = enc == PG_UTF8;
            return SiftStatus::Ok;
        }
        pg_try_eb(&mut *err, || {
            if sub == 0 {
                *arg_b0 = pg::GetDatabaseEncoding() == PG_UTF8;
            } else if sub == 5 {
                let o = &*arg_p0.cast::<SiftOptionsHead>();
                *arg_p1 = sift_options_stemmer(o).cast_mut().cast();
                *arg_p2 = sift_options_fields(o).cast_mut().cast();
                *arg_i1 = i64::from(o.prefix_index);
                *arg_i2 = i64::from(o.analyzer);
                *arg_b0 = o.case_folding;
                *arg_b1 = o.accent_folding;
                *arg_b2 = o.accent_folding_set;
            } else if sub == 6 {
                pg::pg_verify_mbstr(pg::GetDatabaseEncoding(), arg_p0.cast(), *arg_i1 as c_int, false);
            }
        })
    };
    sift_bm25_pg_lz4(
        arg_i0: i64, arg_b0: *mut bool, arg_i1: *mut i64, arg_i3: *mut i64,
        arg_p0: *mut c_void, arg_p1: *mut c_void, arg_i2: i64, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        let _ = err;
        let sub = arg_i0 as c_int;
        #[cfg(feature = "have-lz4")]
        {
            *arg_b0 = true;
            if sub == 1 {
                *arg_i1 = i64::from(LZ4_compressBound(*arg_i1 as c_int));
            } else if sub == 2 {
                *arg_i3 = i64::from(LZ4_compress_default(arg_p0.cast(), arg_p1.cast(), *arg_i1 as c_int, arg_i2 as c_int));
            } else if sub == 3 {
                *arg_i3 = i64::from(LZ4_decompress_safe(arg_p0.cast(), arg_p1.cast(), *arg_i1 as c_int, arg_i2 as c_int));
            }
        }
        #[cfg(not(feature = "have-lz4"))]
        {
            let _ = (arg_i1, arg_p0, arg_p1, arg_i2);
            *arg_b0 = false;
            *arg_i3 = if sub == 2 { 0 } else { -1 };
        }
        SiftStatus::Ok
    };
    sift_bm25_pg_spool(
        arg_i0: i64, arg_p0: *mut c_void, arg_p1: *mut *mut c_void, arg_u0: u64,
        arg_p2: *mut c_void, arg_u1: *mut u64, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        let _ = (arg_p2, arg_u1);
        pg_try_eb(&mut *err, || {
            let sub = arg_i0 as c_int;
            if sub == 0 {
                sift_sw_write_spool32(arg_p0, *arg_p1);
            } else if sub == 1 {
                #[cfg(feature = "testing")]
                sift_test_bm25_spool_wait();
            } else if sub == 2 {
                let _sw = sift_pg_base::pg::PgMcxtGuard::switch(arg_p0.cast());
                *arg_p1 = pg::BufFileCreateTemp(false).cast();
            } else if sub == 3 {
                if pg::BufFileSeek(arg_p0.cast(), 0, 0, 0) != 0 {
                    raise_error(SiftError::invariant("sift: could not rewind the raw position block"));
                }
                if arg_u0 > 0 {
                    pg::BufFileWrite(arg_p0.cast(), *arg_p1, arg_u0 as usize);
                }
            } else if sub == 4 {
                pg::BufFileWrite(arg_p0.cast(), *arg_p1, arg_u0 as usize);
            } else if sub == 5 && !arg_p0.is_null() {
                pg::BufFileClose(arg_p0.cast());
            }
        })
    };
    sift_bm25_pg_limits(
        arg_i0: i64, arg_i1: *mut i64, arg_i2: *mut i64, arg_i3: *mut i64, arg_i4: *mut i64,
        arg_i5: *mut i64, arg_i6: *mut i64, arg_u0: *mut u64, arg_b0: *mut bool, arg_u1: *mut u64,
        arg_u2: *mut u64, arg_u3: *mut u64, arg_u4: *mut u64, arg_u5: *mut u64, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        pg_try_eb(&mut *err, || {
            let sub = arg_i0 as c_int;
            let k = *arg_i1 as c_int;
            if sub == 0 {
                let wm = pg::work_mem;
                *arg_i1 = i64::from(sift_max_expansions);
                *arg_i2 = limit_or(c"query_leaves", SIFT_MAX_LEAVES);
                *arg_i3 = limit_or(c"plan_expansions", SIFT_PLAN_MAX_EXPANSIONS);
                *arg_i4 = i64::from(wm);
                *arg_i5 = limit_or(c"rank_batch_leaves", RANK_BATCH_MAX_LEAVES);
                *arg_i6 = limit_or(c"rank_batch_units", RANK_BATCH_MAX_UNITS);
                *arg_u0 = dict_or_blob_max(*arg_b0, false);
                *arg_u1 = dict_or_blob_max(*arg_b0, true);
                #[cfg(feature = "testing")]
                let run_docs = {
                    let v = sift_test_run_docs.load(Ordering::Relaxed);
                    if v > 0 { v } else { i32::MAX / 2 }
                };
                #[cfg(not(feature = "testing"))]
                let run_docs = i32::MAX / 2;
                *arg_u2 = run_docs as u64;
                let pfx_kb = sift_prefix_gather_kb.load(Ordering::Relaxed).min(wm / 2).max(1);
                *arg_u3 = (pfx_kb as u64) * 1024;
                #[cfg(feature = "testing")]
                let range_b = {
                    let v = sift_test_range_bytes.load(Ordering::Relaxed);
                    if v > 0 { v } else { 65536 }
                };
                #[cfg(not(feature = "testing"))]
                let range_b = 65536;
                *arg_u4 = range_b as u64;
                *arg_u5 = sift_mem_budget_bytes(sift_pg_base::pg::BudgetKind::MAINT_MEM.as_raw(), 1, 1) as u64;
            } else if sub == 1 {
                #[cfg(feature = "testing")]
                {
                    *arg_i1 = i64::from(sift_test_pool_blocks.load(Ordering::Relaxed));
                    *arg_i2 = i64::from(sift_test_segment_postings.load(Ordering::Relaxed));
                    *arg_i3 = i64::from(sift_test_segfmt.load(Ordering::Relaxed));
                    *arg_i4 = i64::from(sift_test_rank_mode.load(Ordering::Relaxed));
                    *arg_i5 = i64::from(sift_test_fanin.load(Ordering::Relaxed));
                    let lim = limit_or(c"run_resident_bytes", *arg_u0 as i64) as u64;
                    *arg_u0 = (*arg_u0).min(lim);
                    *arg_b0 = sift_test_block_tf_check.load(Ordering::Relaxed);
                }
                #[cfg(not(feature = "testing"))]
                {
                    *arg_i4 = -1;
                }
            } else if sub == 2 {
                #[cfg(feature = "testing")]
                if k == 0 {
                    if sift_test_count_gate {
                        sift_test_wait_inval(1);
                    }
                } else if k == 1 {
                    if let Some(cb) = TEST_MERGE_TERM.with(Cell::get) {
                        cb(*arg_u0 as u32, *arg_u1);
                    }
                } else if k == 2 {
                    sift_test_dead_windows.fetch_add(1, Ordering::Relaxed);
                } else if k == 3 {
                    sift_docdir_stats[2].fetch_add(*arg_u0, Ordering::Relaxed);
                } else if k == 4 {
                    if let Some(&(ph, res)) = LIMIT_VISIT_SPECS.get(*arg_u0 as usize) {
                        visit_bm25_named(ph, res);
                    }
                }
                #[cfg(not(feature = "testing"))]
                let _ = k;
            }
        })
    };
    sift_bm25_pg_corrupt(
        arg_i0: i64, arg_p0: *mut HostRel, arg_u0: u64, arg_p1: *mut c_void,
        arg_u1: u64, arg_u2: u64, arg_u3: u64, arg_u4: u64, arg_f0: f64, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        let sub = arg_i0 as c_int;
        let rel_name = if arg_p0.is_null() {
            "sift".to_owned()
        } else {
            let rd = (*arg_p0.cast::<pg::RelationData>()).rd_rel;
            cstr_lossy((*rd).relname.data.as_ptr()).into_owned()
        };
        let e = if sub == 0 {
            SiftError::corrupt_index(format!("sift index \"{rel_name}\" segment {arg_u0} is corrupted"))
                .with_detail(cstr_lossy(arg_p1.cast()).into_owned())
        } else if sub == 1 {
            SiftError::corrupt_index(format!("sift index \"{rel_name}\" segment {arg_u0} is corrupted")).with_detail(
                format!("Header (gen {arg_u1}, {arg_u2} docs, SBs {arg_u3}-{arg_u4}, avgdl {arg_f0}) does not match its directory entry."),
            )
        } else {
            SiftError::host_sqlstate(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                format!("sift index \"{rel_name}\" uses segment format {arg_u0}; this build supports up to {arg_u1}"),
            )
            .with_hint(format!("Upgrade pg_sift to a version that reads format {arg_u0}."))
        };
        if sub == 2 {
            write_error(&mut *err, &e)
        } else {
            pg_try_eb(&mut *err, || raise_error_with_rel(arg_p0, e))
        }
    };
    sift_bm25_pg_cache(
        arg_p1: *mut *mut c_void, arg_p0: *mut c_void, arg_u0: *mut u64,
        arg_u1: *mut u64, arg_b0: *mut bool, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        let _ = err;
        *arg_p1 = if arg_p0.is_null() {
            ptr::null_mut()
        } else {
            (&raw mut (*arg_p0.cast::<pg::RelationData>()).rd_locator).cast()
        };
        *arg_u0 = sift_cache_limit_bytes() as u64;
        *arg_u1 = sift_cache_tick();
        #[cfg(feature = "testing")]
        {
            *arg_b0 = sift_cache_stress;
        }
        #[cfg(not(feature = "testing"))]
        {
            *arg_b0 = false;
        }
        SiftStatus::Ok
    };
    sift_bm25_pg_directory(
        arg_i0: i64, arg_p0: *mut c_void, arg_p1: *mut *mut c_void, arg_i1: *mut i64,
        arg_u0: *mut u64, arg_u1: *mut u64, arg_f0: *mut f64, arg_f1: *mut f64, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        let sub = arg_i0 as c_int;
        if sub == 0 {
            let d = &*arg_p0.cast::<CSiftDirSnapshot>();
            let meta = &*d.meta.as_ptr().cast::<MetaPageHead>();
            let hdr_sz = size_of::<CSiftDirSnapshot>();
            let total = hdr_sz + (d.nsegs.max(0) as usize) * size_of::<SiftSegEntry>();
            *arg_p1 = opt_slice(arg_p0.cast::<u8>(), total)[hdr_sz..].as_ptr().cast_mut().cast();
            *arg_i1 = i64::from(d.nsegs);
            *arg_u0 = u64::from(d.version);
            *arg_u1 = total as u64;
            *arg_f0 = f64::from(meta.k1);
            *arg_f1 = f64::from(meta.b);
            SiftStatus::Ok
        } else if sub == 2 {
            pg_try_eb(&mut *err, || {
                let o = &*sift_index_options(arg_p0.cast());
                *arg_f0 = f64::from(o.k1 as f32);
                *arg_f1 = f64::from(o.b as f32);
            })
        } else if sub == 6 {
            let d = &*(*arg_p1).cast::<CSiftDirSnapshot>();
            let meta = &*d.meta.as_ptr().cast::<MetaPageHead>();
            let n = d.nsegs.max(0) as usize;
            let hdr_sz = size_of::<CSiftDirSnapshot>();
            let bytes = opt_slice((*arg_p1).cast::<u8>(), hdr_sz + n * size_of::<SiftSegEntry>());
            let has_layout = opt_slice(bytes[hdr_sz..].as_ptr().cast::<SiftSegEntry>(), n)
                .iter()
                .any(|s| matches!(s.kind, 1 | 2 | 3));
            if meta.analyzer_hash != *arg_u0 as u32 && has_layout {
                let rd = (*arg_p0.cast::<pg::RelationData>()).rd_rel;
                let rel_name = cstr_lossy((*rd).relname.data.as_ptr());
                let e = SiftError::prereq(
                    format!("index \"{rel_name}\" was built with other analyzer options"),
                    "Use REINDEX to apply the new options.",
                );
                return write_error(&mut *err, &e);
            }
            SiftStatus::Ok
        } else {
            SiftStatus::Ok
        }
    };
    sift_bm25_pg_query(
        arg_i0: i64, arg_i1: *mut i64, arg_p2: *mut c_void, arg_p0: *mut *mut c_void,
        arg_p1: *mut *mut c_void, arg_b0: *mut bool, err: *mut SiftErrBuf,
    ) -> SiftStatus => {
        let sub = arg_i0 as c_int;
        if sub == 0 {
            let lim = *arg_i1 as c_int;
            let e = SiftError::limit(
                format!("sift query exceeds the limit of {lim} leaves across predicates"),
                "Combine fewer @@> predicates or simplify the query.",
            );
            return write_error(&mut *err, &e);
        } else if sub == 3 {
            let bsb = &*(*arg_p0).cast::<SiftTidBridgeSB<SIFT_PAGEMASK_WORDS>>();
            let pages = opt_slice((*arg_p1).cast::<u64>(), SIFT_PAGEMASK_WORDS);
            let out = opt_slice_mut(arg_p2.cast::<u64>(), SIFT_PAGEMASK_WORDS);
            let mut any = 0u64;
            for ((o, &p), &m) in out.iter_mut().zip(pages).zip(&bsb.page_mask) {
                let v = p & m;
                *o = v;
                any |= v;
            }
            *arg_b0 = any != 0;
        }
        SiftStatus::Ok
    };
}

bm25_req_exports! {
    bm25_pg_limit(a: &mut Limit) => {
        let name = match a.kind {
            1 => Some(c"term_tf"),
            2 => Some(c"doc_length"),
            3 => Some(c"boost"),
            4 => Some(c"doc_terms"),
            5 => Some(c"max_segments"),
            6 => Some(c"cscan_limit_hint"),
            7 => Some(c"semi_set"),
            8 => Some(c"term_bytes"),
            9 => Some(c"bm25_facet_chunk_sbs"),
            10 => Some(c"bm25_facet_sort_kb"),
            _ => None,
        };
        if let Some(n) = name {
            a.value = limit_or(n, a.value as i64) as u64;
        }
    };
    bm25_pg_test_setting(a: &mut TestSetting) => {
        #[cfg(feature = "testing")]
        {
            a.setting = match a.setting {
                1 => i64::from(sift_test_no_heap_positions),
                2 => i64::from(sift_test_range_bytes.load(Ordering::Relaxed)),
                3 => i64::from(sift_test_segfmt.load(Ordering::Relaxed)),
                4 => i64::from(sift_test_fail_merge),
                5 => i64::from(sift_test_fail_who),
                6 => i64::from(sift_test_create_format1),
                7 => i64::from(sift_test_page_text),
                8 => 1,
                _ => 0,
            };
        }
        #[cfg(not(feature = "testing"))]
        {
            a.setting = 0;
        }
    };
    bm25_pg_resource_id(a: &mut CountVisit) => {
        #[cfg(feature = "testing")]
        {
            if a.resource >= 1 && let Some(&(ph, res)) = RES_VISIT_SPECS.get((a.resource - 1) as usize) {
                visit_bm25_named(ph, res);
            }
        }
        #[cfg(not(feature = "testing"))]
        let _ = a;
    };
    bm25_pg_build_info_rows(a: &mut BuildInfoRows) => {
        let fc = a.call.cast::<pg::FunctionCallInfoBaseData>();
        let rs = (*fc).resultinfo.cast::<pg::ReturnSetInfo>();
        pg::InitMaterializedSRF(fc, 0);
        let pg_ver = pg::GetConfigOption(c"server_version".as_ptr(), false, false);
        #[cfg(feature = "have-lz4")]
        let lz4_ver = LZ4_versionString();
        #[cfg(not(feature = "have-lz4"))]
        let lz4_ver = c"no".as_ptr();
        #[cfg(feature = "have-zstd")]
        let zstd_ver = ZSTD_versionString();
        #[cfg(not(feature = "have-zstd"))]
        let zstd_ver = c"no".as_ptr();
        let asserts_s = if cfg!(feature = "testing") { c"on".as_ptr() } else { c"off".as_ptr() };
        *a = BuildInfoRows {
            call: a.call,
            store: (*rs).setResult.cast(),
            descriptor: (*rs).setDesc.cast(),
            context: c"6.0".as_ptr().cast_mut().cast(),
            values: pg_ver.cast_mut().cast(),
            nulls: lz4_ver.cast_mut().cast(),
            data: zstd_ver.cast_mut().cast(),
            result: asserts_s.cast_mut().cast(),
        };
    };
}
