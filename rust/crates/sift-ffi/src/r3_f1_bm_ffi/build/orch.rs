//! Rust orchestration for Format 1 index build (`src/col/f1/build/{spill,run,from_index,choose,scope}.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::col::{SIFT_COLS_INT, SIFT_COLS_STR};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::pg::INVALID_XID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_codec::f8_key;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::ffi_guard;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::{SiftColRowC, SiftColRowRefC};
use crate::flip2_f1::batch_copy::{sift_cbatch_row, sift_cbatch_row_free, sift_rs_cbatch_add_ver};
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::sift_host_pg_mcxt_reset;
use crate::r3_f1_bm_ffi::build::ColRangesC;
use crate::r3_f1_bm_ffi::build::ranges::sift_rs_colb_range_of_key;
use crate::r3_f1_bm_ffi::order::streams::sift_rs_colk_streams;
use crate::r3_f1_bm_ffi::root::rowfile_driver_ffi::{
    sift_rs_rowfile_bytes, sift_rs_rowfile_close, sift_rs_rowfile_create, sift_rs_rowfile_get,
    sift_rs_rowfile_put, sift_rs_rowfile_seal,
};
#[cfg(feature = "testing")]
use crate::r3_f1_bm_ffi::root::spool_driver_ffi::sift_rs_chunkspool_bytes;
use crate::r3_f1_bm_ffi::root::spool_driver_ffi::{
    sift_rs_chunkspool_add_rows, sift_rs_chunkspool_close, sift_rs_chunkspool_create,
    sift_rs_chunkspool_read_into, sift_rs_chunkspool_seal,
};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::pagg::sift_rs_cseg_rollup_bytes;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{sift_rs_cseg_close, sift_rs_cseg_open};
use crate::r3_f1_bm_ffi::seg::zone_prune::sift_rs_cseg_kinds_exact;
use crate::r3_f1_ws_ffi::wbuf::batches::sift_rs_cwbuf_inserted_since;
use crate::r3_f1_ws_ffi::wbuf::lookup::sift_rs_cwbuf_summary;

const SIFT_SEG_WBUF_OPEN: u8 = 2;
const SIFT_SEG_WBUF_SEALED: u8 = 3;
const SIFT_SEG_SCOPE: u16 = 0x0008;
const SIFT_ROWS_COUNT: c_int = 0;

#[inline]
fn crun_key(def: &SiftColDef, raw: i64) -> i64 {
    if def.store == SIFT_COLS_INT {
        raw
    } else {
        (raw as u64 ^ (1u64 << 63)) as i64
    }
}

#[inline]
fn key_of_val(def: &SiftColDef, v: &SiftColValueC) -> i64 {
    if def.store == SIFT_COLS_INT {
        v.v as i64
    } else {
        let f = f64::from_bits(v.v as u64);
        crun_key(def, f8_key(f))
    }
}

#[inline]
fn range_of_val(g: &ColRangesC, v: &SiftColValueC) -> usize {
    if v.isnull || v.overflow {
        (g.n - 1).max(0) as usize
    } else {
        let def = unsafe { &*g.def.cast::<SiftColDef>() };
        unsafe { sift_rs_colb_range_of_key(g, key_of_val(def, v)) }.max(0) as usize
    }
}

#[inline]
fn range_of_row(g: &ColRangesC, b: *const SiftColBatchC, r: u32) -> usize {
    let kv = unsafe { &*(*b).col.add(g.leaf as usize) };
    let bit = |p: *const u64| -> bool {
        !p.is_null() && unsafe { ((*p.add((r >> 6) as usize)) >> (r & 63)) & 1 != 0 }
    };
    if bit(kv.nulls) || bit(kv.ovf) {
        (g.n - 1).max(0) as usize
    } else {
        let def = unsafe { &*g.def.cast::<SiftColDef>() };
        let k = unsafe { *kv.key.add(r as usize) };
        unsafe { sift_rs_colb_range_of_key(g, crun_key(def, k)) }.max(0) as usize
    }
}

/// Rust implementation of `r3_copy_row` (deep-copies a `SiftColRow` into `mcxt`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_copy_row(
    sc: *const SiftColSchema,
    src: *const SiftColRowC,
    dst: *mut SiftColRowC,
    mcxt: *mut HostMemCtx,
) {
    let sr = unsafe { &*src };
    let dr = unsafe { &mut *dst };
    let nc = sr.ncols.max(0) as usize;
    dr.tid = sr.tid;
    dr.ncols = sr.ncols;
    dr.val = unsafe { host_alloc(mcxt, nc.max(1) * size_of::<SiftColValueC>(), 8, false) }
        .cast::<SiftColValueC>();
    dr.elem = unsafe { host_alloc(mcxt, nc.max(1) * size_of::<*mut SiftColValueC>(), 8, true) }
        .cast::<*mut SiftColValueC>();
    if nc > 0 {
        unsafe { ptr::copy_nonoverlapping(sr.val, dr.val, nc) };
    }
    let cols = unsafe { core::slice::from_raw_parts((*sc).cols, nc) };
    for (c, def) in cols.iter().enumerate() {
        if def.parent < 0 {
            let sv = unsafe { &*sr.val.add(c) };
            if def.store == SIFT_COLS_STR && !sv.isnull {
                let len = sv.len as usize;
                let s = unsafe { host_alloc(mcxt, len.max(1), 1, false) }.cast::<u8>();
                if len > 0 {
                    unsafe { ptr::copy_nonoverlapping(sv.as_str_ptr(), s, len) };
                }
                unsafe { (*dr.val.add(c)).v = s as usize };
            }
        } else {
            let se = unsafe { *sr.elem.add(c) };
            if !se.is_null() {
                let pv = unsafe { &*sr.val.add(def.parent as usize) };
                let n = if pv.isnull {
                    0usize
                } else {
                    (pv.v as i64).max(0) as usize
                };
                let de =
                    unsafe { host_alloc(mcxt, n.max(1) * size_of::<SiftColValueC>(), 8, false) }
                        .cast::<SiftColValueC>();
                if n > 0 {
                    unsafe { ptr::copy_nonoverlapping(se, de, n) };
                }
                unsafe { *dr.elem.add(c) = de };
                if def.store == SIFT_COLS_STR {
                    for i in 0..n {
                        let ev = unsafe { &mut *de.add(i) };
                        if !ev.isnull {
                            let len = ev.len as usize;
                            let s = unsafe { host_alloc(mcxt, len.max(1), 1, false) }.cast::<u8>();
                            if len > 0 {
                                unsafe { ptr::copy_nonoverlapping(ev.as_str_ptr(), s, len) };
                            }
                            ev.v = s as usize;
                        }
                    }
                }
            }
        }
    }
}

/// Rust implementation of `r3_spill_row_bytes` (measures packed bytes per row over held batches).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_colb_spill_row_bytes(
    sc: *const SiftColSchema,
    batches: *const *const SiftColBatchC,
    nbatches: c_int,
    held_rows: u64,
    block: usize,
    scratch: *mut StringInfoDataC,
    out_pr: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let stride = (held_rows / 4096).max(1);
        let (mut seen, mut taken) = (0u64, 0u64);
        let mut f: *mut c_void = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_rs_rowfile_create(sc, scratch, SIFT_ROWS_COUNT, block, false, &mut f, eb)
        })?;
        let mut row: SiftColRowC = unsafe { MaybeUninit::zeroed().assume_init() };
        let step = (|| -> Result<(), SiftError> {
            for bi in 0..(nbatches.max(0) as usize) {
                let ba = unsafe { *batches.add(bi) };
                let nrows = unsafe { (*ba).nrows };
                for r in 0..nrows {
                    let cur = seen;
                    seen += 1;
                    if cur % stride == 0 {
                        unsafe { sift_cbatch_row(ba, r, &mut row) };
                        host_try(|eb| unsafe { sift_rs_rowfile_put(f, &row, 0, 0, eb) })?;
                        taken += 1;
                    }
                }
            }
            host_try(|eb| unsafe { sift_rs_rowfile_seal(f, eb) })
        })();
        unsafe { sift_cbatch_row_free(&mut row) };
        let bytes = unsafe { sift_rs_rowfile_bytes(f) };
        let cl = host_try(|eb| unsafe { sift_rs_rowfile_close(f, eb) });
        step?;
        cl?;
        unsafe { *out_pr = (bytes as f64) / (taken.max(1) as f64) };
        Ok(())
    })
}

/// Rust implementation of `colb_spill_batch`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_colb_spill_batch(
    g: *const ColRangesC,
    scx: *mut HostMemCtx,
    plan: *mut c_void,
    chunks: *mut *mut c_void,
    files: *mut *mut c_void,
    rows_cnt: *mut u64,
    batch: *const SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let gr = unsafe { &*g };
        let ng = gr.n.max(0) as usize;
        let nr = unsafe { (*batch).nrows };
        if !plan.is_null() {
            let mut rng = vec![0u16; nr as usize];
            let mut start = vec![0u32; ng + 1];
            for r in 0..nr {
                let i = range_of_row(gr, batch, r);
                rng[r as usize] = i as u16;
                start[i + 1] += 1;
            }
            for i in 0..ng {
                start[i + 1] += start[i];
            }
            let mut fill = start[..ng].to_vec();
            let mut refs = vec![SiftColRowRefC { b: batch, row: 0 }; nr as usize];
            for r in 0..nr {
                let bkt = rng[r as usize] as usize;
                refs[fill[bkt] as usize] = SiftColRowRefC { b: batch, row: r };
                fill[bkt] += 1;
            }
            for i in 0..ng {
                let cnt = start[i + 1] - start[i];
                if cnt == 0 {
                    continue;
                }
                let mut sp = unsafe { *chunks.add(i) };
                if sp.is_null() {
                    host_try(|eb| unsafe { sift_rs_chunkspool_create(scx, plan, &mut sp, eb) })?;
                    unsafe { *chunks.add(i) = sp };
                }
                host_try(|eb| unsafe {
                    sift_rs_chunkspool_add_rows(sp, refs.as_ptr().add(start[i] as usize), cnt, eb)
                })?;
                unsafe { *rows_cnt.add(i) += u64::from(cnt) };
            }
            return Ok(());
        }
        let mut row: SiftColRowC = unsafe { MaybeUninit::zeroed().assume_init() };
        let res = (|| -> Result<(), SiftError> {
            for r in 0..nr {
                unsafe { sift_cbatch_row(batch, r, &mut row) };
                let i = range_of_val(gr, unsafe { &*row.val.add(gr.leaf as usize) });
                host_try(|eb| unsafe { sift_rs_rowfile_put(*files.add(i), &row, 0, 0, eb) })?;
                unsafe { *rows_cnt.add(i) += 1 };
            }
            Ok(())
        })();
        unsafe { sift_cbatch_row_free(&mut row) };
        res
    })
}

/// Rust implementation of `colb_spill_finish` core spool drain loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_colb_spill_finish_drain(
    ng: c_int,
    has_plan: bool,
    chunks: *mut *mut c_void,
    files: *mut *mut c_void,
    rows_cnt: *const u64,
    target: u64,
    rcx: *mut HostMemCtx,
    row: *mut SiftColRowC,
    batch_io: *mut *mut SiftColBatchC,
    flush_run_cb: unsafe extern "C" fn(ctx: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus,
    switch_rcx_cb: unsafe extern "C" fn(rcx: *mut HostMemCtx) -> *mut HostMemCtx,
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let n = ng.max(0) as usize;
        for k in 0..n {
            if has_plan {
                let c = unsafe { *chunks.add(k) };
                if !c.is_null() {
                    host_try(|eb| unsafe { sift_rs_chunkspool_seal(c, eb) })?;
                }
            } else {
                host_try(|eb| unsafe { sift_rs_rowfile_seal(*files.add(k), eb) })?;
            }
        }
        #[cfg(feature = "testing")]
        {
            for k in 0..n {
                let b = if !has_plan {
                    unsafe { sift_rs_rowfile_bytes(*files.add(k)) }
                } else {
                    let c = unsafe { *chunks.add(k) };
                    if c.is_null() {
                        0
                    } else {
                        unsafe { sift_rs_chunkspool_bytes(c) }
                    }
                };
                crate::r3_f1_bm_ffi::build::sift_test_col_spill_bytes
                    .fetch_add(b as c_int, Ordering::Relaxed);
                crate::r3_f1_bm_ffi::build::sift_test_col_spill_rows
                    .fetch_add(unsafe { *rows_cnt.add(k) } as c_int, Ordering::Relaxed);
            }
        }
        let mut i = 0usize;
        while i < n {
            let mut rows = 0u64;
            let mut j = i;
            while j < n && (j == i || rows + unsafe { *rows_cnt.add(j) } <= target) {
                rows += unsafe { *rows_cnt.add(j) };
                j += 1;
            }
            for k in i..j {
                if has_plan {
                    let c = unsafe { *chunks.add(k) };
                    if !c.is_null() {
                        loop {
                            let mut got = false;
                            let b = unsafe { *batch_io };
                            host_try(|eb| unsafe {
                                sift_rs_chunkspool_read_into(c, b, &mut got, eb)
                            })?;
                            if !got {
                                break;
                            }
                            if u64::from(unsafe { (*(*batch_io)).nrows }) >= target {
                                host_try(|eb| unsafe { flush_run_cb(ctx, eb) })?;
                            }
                        }
                        host_try(|eb| unsafe { sift_rs_chunkspool_close(c, eb) })?;
                    }
                } else {
                    let f = unsafe { *files.add(k) };
                    let rk = unsafe { *rows_cnt.add(k) };
                    for _ in 0..rk {
                        let old = unsafe { switch_rcx_cb(rcx) };
                        let (mut xmin, mut cmin, mut more) = (0u32, 0u32, false);
                        let st = host_try(|eb| unsafe {
                            sift_rs_rowfile_get(f, row, &mut xmin, &mut cmin, &mut more, eb)
                        });
                        let _ = unsafe { switch_rcx_cb(old) };
                        st?;
                        if !more {
                            return Err(SiftError::Invariant {
                                msg: "sift_col build: the file of a key range ends before its rows"
                                    .into(),
                            });
                        }
                        host_try(|eb| unsafe {
                            sift_rs_cbatch_add_ver(*batch_io, row, INVALID_XID, 0, eb)
                        })?;
                        host_try(|eb| unsafe { sift_host_pg_mcxt_reset(rcx, eb) })?;
                        if u64::from(unsafe { (*(*batch_io)).nrows }) >= target {
                            host_try(|eb| unsafe { flush_run_cb(ctx, eb) })?;
                        }
                    }
                    host_try(|eb| unsafe { sift_rs_rowfile_close(f, eb) })?;
                }
            }
            host_try(|eb| unsafe { flush_run_cb(ctx, eb) })?;
            i = j;
        }
        Ok(())
    })
}

/// Rust implementation of `colb_scope_say_rollup` segment rollup-bytes loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_scope_rollup_bytes(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    out_bytes: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut bytes = 0.0f64;
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let mut seg: *mut SiftColSegmentC = ptr::null_mut();
            host_try(|eb| unsafe { sift_rs_cseg_open(index, e, mcxt, &mut seg, eb) })?;
            let mut rb = 0.0f64;
            let r = host_try(|eb| unsafe { sift_rs_cseg_rollup_bytes(seg, 64, &mut rb, eb) });
            let cl = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
            r?;
            cl?;
            bytes += rb;
        }
        unsafe { *out_bytes = bytes };
        Ok(())
    })
}

/// Rust implementation of `colb_old_open` segment/wbuf validation loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_colb_old_check_segs(
    view: *mut c_void,
    sc: *const SiftColSchema,
    seg_cx: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    track: bool,
    key_cut: bool,
    cut: *const c_int,
    ncut: c_int,
    next_xid: u32,
    same_leaves_cb: unsafe extern "C" fn(
        seg_sc: *const SiftColSchema,
        idx_sc: *const SiftColSchema,
        view: *mut c_void,
    ) -> bool,
    xstamp_ok_cb: unsafe extern "C" fn(ents: *const SiftSegEntry, n: c_int) -> bool,
    in_out: *mut SiftSegEntry,
    nin_out: *mut c_int,
    bufs_out: *mut SiftSegEntry,
    nbufs_out: *mut c_int,
    rows_out: *mut u64,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut nin: usize = 0;
        let mut nbufs: usize = 0;
        let mut rows: u64 = 0;
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if e.kind == SIFT_SEG_IMMUTABLE {
                unsafe { *in_out.add(nin) = *e };
                nin += 1;
                rows += e.ndocs;
            } else if e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED {
                let (mut r, mut p) = (0u64, 0u64);
                host_try(|eb| unsafe {
                    sift_rs_cwbuf_summary(view, e as *const _ as *const _, &mut r, &mut p, eb)
                })?;
                if r > 0 {
                    unsafe { *bufs_out.add(nbufs) = *e };
                    nbufs += 1;
                    rows += r;
                }
            }
        }
        unsafe {
            *nin_out = nin as c_int;
            *nbufs_out = nbufs as c_int;
            *rows_out = rows;
        }
        let mut why: *const c_char = ptr::null();
        if nin + nbufs == 0 {
            why = c"the index holds no rows".as_ptr();
        }
        for i in 0..nin {
            if !why.is_null() {
                break;
            }
            let e = unsafe { &*in_out.add(i) };
            if (e.flags & SIFT_SEG_SCOPE) != 0 {
                why = c"the index has scope segments".as_ptr();
                break;
            }
            let mut seg: *mut SiftColSegmentC = ptr::null_mut();
            host_try(|eb| unsafe { sift_rs_cseg_open(view, e, seg_cx, &mut seg, eb) })?;
            let mut exact = false;
            let r = (|| -> Result<(), SiftError> {
                if !unsafe { same_leaves_cb((*seg).schema, sc, view) } {
                    why = c"the index has other column leaves".as_ptr();
                } else {
                    host_try(|eb| unsafe { sift_rs_cseg_kinds_exact(seg, &mut exact, eb) })?;
                    if !exact {
                        why = c"a segment does not keep the kinds of its values".as_ptr();
                    }
                }
                Ok(())
            })();
            let cl = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
            r?;
            cl?;
            host_try(|eb| unsafe { sift_host_pg_mcxt_reset(seg_cx, eb) })?;
        }
        if why.is_null() && track {
            for i in 0..nbufs {
                let e = unsafe { bufs_out.add(i) };
                let mut ins = 0u64;
                host_try(|eb| unsafe {
                    sift_rs_cwbuf_inserted_since(view, e.cast(), sc, next_xid, &mut ins, eb)
                })?;
                if ins > 0 {
                    why = c"a write buffer record does not say who inserted it".as_ptr();
                    break;
                }
            }
        }
        if why.is_null() && track && nin > 0 && !unsafe { xstamp_ok_cb(in_out, nin as c_int) } {
            why = c"a segment does not say who inserted its rows".as_ptr();
        }
        for i in 0..nin {
            if !why.is_null() {
                break;
            }
            let e = unsafe { &*in_out.add(i) };
            let mut seg: *mut SiftColSegmentC = ptr::null_mut();
            host_try(|eb| unsafe { sift_rs_cseg_open(view, e, seg_cx, &mut seg, eb) })?;
            let mut st = false;
            let mut loose = false;
            let r = host_try(|eb| unsafe {
                sift_rs_colk_streams(&mut st, &seg, 1, cut, ncut, seg_cx, &mut loose, eb)
            });
            let cl = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
            r?;
            cl?;
            host_try(|eb| unsafe { sift_host_pg_mcxt_reset(seg_cx, eb) })?;
            if loose || (key_cut && !st) {
                why = c"the segments are cut by another key".as_ptr();
            }
        }
        unsafe { *why_out = why };
        Ok(())
    })
}

/// Formats the `colb_choose` NOTICE detail string in pure Rust into `mcxt`.
///
/// # Safety
/// All non-null string pointers must be valid NUL-terminated C strings.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_colb_format_choose_detail(
    mcxt: *mut HostMemCtx,
    os: bool,
    has_old: bool,
    old_rows: u64,
    old_blocks: u32,
    old_us: f64,
    old_refusal: *const c_char,
    has_bt: bool,
    bt_name: *const c_char,
    bt_reads: f64,
    bt_rand_reads: f64,
    bt_rand_us: f64,
    bt_measured: bool,
    bt_us: f64,
    participants: c_int,
    bt_be_us: f64,
    ranges: bool,
    heap_priced: bool,
    hblks: u32,
    heap_mb: f64,
    heap_us: f64,
    btrees: *const c_char,
    sp_leaves: c_int,
) -> *mut c_char {
    use core::fmt::Write;
    let cstr = |p: *const c_char| -> &str {
        if p.is_null() {
            ""
        } else {
            unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
        }
    };
    let mut s = String::with_capacity(512);
    if os {
        let _ = write!(
            s,
            "index it replaces: {old_rows} entries in {old_blocks} blocks, no heap block, no temporary files for the rows, {:.2} s. ",
            old_us / 1e6
        );
    } else if has_old {
        let _ = write!(
            s,
            "the index it replaces cannot give the rows: {}. ",
            cstr(old_refusal)
        );
    }
    if has_bt {
        let m = if bt_measured { "measured" } else { "set" };
        let es = if participants == 1 { "" } else { "es" };
        let _ = write!(
            s,
            "btree \"{}\": {:.0} heap blocks, {:.0} at random, at {:.1} us ({m}), no temporary files for the rows, {:.2} s with {participants} process{es}",
            cstr(bt_name),
            bt_reads,
            bt_rand_reads,
            bt_rand_us,
            bt_us / 1e6
        );
        if heap_priced && bt_be_us < 1e6 {
            let _ = write!(s, ", as long as the key ranges at {:.1} us", bt_be_us);
        }
        s.push_str(". ");
    }
    let kind = if ranges { "key ranges" } else { "heap scan" };
    let _ = write!(s, "{kind}: {hblks} heap blocks");
    if ranges && heap_priced {
        let _ = write!(s, ", {:.0} MB of temporary files", heap_mb);
    } else if ranges {
        s.push_str(", temporary files not priced");
    } else {
        s.push_str(", no temporary files for the rows");
    }
    if heap_priced {
        let _ = write!(s, ", {:.2} s", heap_us / 1e6);
    }
    s.push_str(". ");
    let bts = cstr(btrees);
    if !bts.is_empty() {
        let _ = write!(s, "Btrees: {bts}. ");
    }
    if sp_leaves > 0 {
        let pl = if sp_leaves == 1 { "" } else { "s" };
        let _ = write!(
            s,
            "The segment writer sorts the entries of {sp_leaves} leaf{pl} (order arrays and point directories) on temporary files, from whichever path the rows come."
        );
    }
    s.push('\0');
    let dst = unsafe { host_alloc(mcxt, s.len(), 1, false) }.cast::<c_char>();
    unsafe { ptr::copy_nonoverlapping(s.as_ptr().cast::<c_char>(), dst, s.len()) };
    dst
}
