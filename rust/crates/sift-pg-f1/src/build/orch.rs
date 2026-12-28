use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::bm25::consts::{SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED};
use crate::build::ColRangesC;
use crate::build::ranges::sift_rs_colb_range_of_key;
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowC, SiftColRowRefC};
use crate::core::batch_copy::{sift_cbatch_row, sift_cbatch_row_free, sift_rs_cbatch_add_ver};
use crate::order::streams::sift_rs_colk_streams;
use crate::pg::mcxt::host_mcxt_reset;
#[cfg(feature = "testing")]
use crate::root::chunk_spool::sift_rs_chunkspool_bytes;
use crate::root::chunk_spool::{
    sift_rs_chunkspool_add_rows, sift_rs_chunkspool_create, sift_rs_chunkspool_read_into,
    sift_rs_chunkspool_seal,
};
use crate::root::rowfile::{
    sift_rs_rowfile_bytes, sift_rs_rowfile_close, sift_rs_rowfile_create, sift_rs_rowfile_get,
    sift_rs_rowfile_put, sift_rs_rowfile_seal,
};
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::pagg::sift_rs_cseg_rollup_bytes;
use crate::seg::zone_prune::cseg_kinds_exact_impl;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use crate::table::col::gorder::StringInfoDataC;
use crate::table::host_helpers::host_alloc;
use crate::wbuf::batches::sift_rs_cwbuf_inserted_since;
use crate::wbuf::lookup::sift_rs_cwbuf_summary;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::col::{SIFT_COLS_INT, SIFT_COLS_STR};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::pg::INVALID_XID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_codec::f8_key;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
const SIFT_ROWS_COUNT: c_int = 0;
use crate::order::crun_key;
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
    unsafe {
        if v.isnull || v.overflow {
            (g.n - 1).max(0) as usize
        } else {
            let def = &*g.def.cast::<SiftColDef>();
            sift_rs_colb_range_of_key(g, key_of_val(def, v)).max(0) as usize
        }
    }
}
#[inline]
fn range_of_row(g: &ColRangesC, b: &SiftColBatchC, r: u32) -> usize {
    unsafe {
        let kv = &*b.col.add(g.leaf as usize);
        let bit = |p: *const u64| -> bool {
            !p.is_null() && ((*p.add((r >> 6) as usize)) >> (r & 63)) & 1 != 0
        };
        if bit(kv.nulls) || bit(kv.ovf) {
            (g.n - 1).max(0) as usize
        } else {
            let (def, k) = (&*g.def.cast::<SiftColDef>(), *kv.key.add(r as usize));
            sift_rs_colb_range_of_key(g, crun_key(def, k)).max(0) as usize
        }
    }
}
pub unsafe fn sift_rs_colb_copy_row(
    sc: *const SiftColSchema,
    sr: &SiftColRowC,
    dst: *mut SiftColRowC,
    mcxt: *mut HostMemCtx,
) {
    unsafe {
        let dr = &mut *dst;
        let nc = sr.ncols.max(0) as usize;
        dr.tid = sr.tid;
        dr.ncols = sr.ncols;
        dr.val = (host_alloc(mcxt, nc.max(1) * size_of::<SiftColValueC>(), 8, false))
            .cast::<SiftColValueC>();
        dr.elem = (host_alloc(mcxt, nc.max(1) * size_of::<*mut SiftColValueC>(), 8, true))
            .cast::<*mut SiftColValueC>();
        if nc > 0 {
            ptr::copy_nonoverlapping(sr.val, dr.val, nc);
        }
        let cols = core::slice::from_raw_parts((*sc).cols, nc);
        for (c, def) in cols.iter().enumerate() {
            if def.parent < 0 {
                let sv = &*sr.val.add(c);
                if def.store == SIFT_COLS_STR && !sv.isnull {
                    let len = sv.len as usize;
                    let s = host_alloc(mcxt, len.max(1), 1, false).cast::<u8>();
                    if len > 0 {
                        ptr::copy_nonoverlapping(sv.as_str_ptr(), s, len);
                    }
                    (*dr.val.add(c)).v = s as usize;
                }
            } else {
                let se = *sr.elem.add(c);
                if !se.is_null() {
                    let pv = &*sr.val.add(def.parent as usize);
                    let n = if pv.isnull {
                        0usize
                    } else {
                        (pv.v as i64).max(0) as usize
                    };
                    let de = (host_alloc(mcxt, n.max(1) * size_of::<SiftColValueC>(), 8, false))
                        .cast::<SiftColValueC>();
                    if n > 0 {
                        ptr::copy_nonoverlapping(se, de, n);
                    }
                    *dr.elem.add(c) = de;
                    if def.store == SIFT_COLS_STR {
                        for i in 0..n {
                            let ev = &mut *de.add(i);
                            if !ev.isnull {
                                let len = ev.len as usize;
                                let s = host_alloc(mcxt, len.max(1), 1, false).cast::<u8>();
                                if len > 0 {
                                    ptr::copy_nonoverlapping(ev.as_str_ptr(), s, len);
                                }
                                ev.v = s as usize;
                            }
                        }
                    }
                }
            }
        }
    }
}
pub unsafe fn sift_rs_colb_spill_row_bytes(
    sc: *const SiftColSchema,
    batches: *const *const SiftColBatchC,
    nbatches: c_int,
    held_rows: u64,
    block: usize,
    scratch: *mut StringInfoDataC,
    out_pr: &mut f64,
) -> Result<(), SiftError> {
    unsafe {
        {
            let stride = (held_rows / 4096).max(1);
            let (mut seen, mut taken) = (0u64, 0u64);
            let f: *mut c_void = sift_pg_base::guard::result_out(ptr::null_mut(), |output| {
                sift_rs_rowfile_create(sc, scratch, SIFT_ROWS_COUNT, block, false, output)
            })?;
            let mut row = SiftColRowC::default();
            let step = (|| -> Result<(), SiftError> {
                for &ba in opt_slice(batches, nbatches.max(0) as usize) {
                    let nrows = (*ba).nrows;
                    for r in 0..nrows {
                        let cur = seen;
                        seen += 1;
                        if cur % stride == 0 {
                            sift_cbatch_row(ba, r, &mut row);
                            (sift_rs_rowfile_put(f.cast(), &row, 0, 0))?;
                            taken += 1;
                        }
                    }
                }
                sift_rs_rowfile_seal(f.cast())
            })();
            sift_cbatch_row_free(&mut row);
            let bytes = sift_rs_rowfile_bytes(f);
            let cl = sift_rs_rowfile_close(f.cast());
            step?;
            cl?;
            *out_pr = (bytes as f64) / (taken.max(1) as f64);
            Ok(())
        }
    }
}
pub(crate) unsafe fn sift_rs_colb_spill_batch(
    g: *const ColRangesC,
    scx: *mut HostMemCtx,
    plan: *mut sift_abi::handles::Plan,
    chunks: *mut *mut c_void,
    files: *mut *mut c_void,
    rows_cnt: *mut u64,
    batch: *const SiftColBatchC,
) -> Result<(), SiftError> {
    unsafe {
        let gr = &*g;
        let ng = gr.n.max(0) as usize;
        let nr = (*batch).nrows;
        if !plan.is_null() {
            let mut rng = vec![0u16; nr as usize];
            let mut start = vec![0u32; ng + 1];
            for r in 0..nr {
                let i = range_of_row(gr, &*(batch), r);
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
                let mut sp = *chunks.add(i);
                if sp.is_null() {
                    (sift_rs_chunkspool_create(scx, plan, &mut sp))?;
                    *chunks.add(i) = sp;
                }
                (sift_rs_chunkspool_add_rows(
                    sp.cast(),
                    refs.as_ptr().add(start[i] as usize),
                    cnt,
                ))?;
                *rows_cnt.add(i) += u64::from(cnt);
            }
            return Ok(());
        }
        let mut row = SiftColRowC::default();
        let res = (|| -> Result<(), SiftError> {
            for r in 0..nr {
                sift_cbatch_row(batch, r, &mut row);
                let i = range_of_val(gr, &*row.val.add(gr.leaf as usize));
                (sift_rs_rowfile_put(*files.add(i).cast(), &row, 0, 0))?;
                *rows_cnt.add(i) += 1;
            }
            Ok(())
        })();
        sift_cbatch_row_free(&mut row);
        res
    }
}
pub(crate) struct SiftRsColbSpillFinishDrainArgs {
    pub(crate) ng: c_int,
    pub(crate) has_plan: bool,
    pub(crate) chunks: *mut *mut c_void,
    pub(crate) files: *mut *mut c_void,
    pub(crate) rows_cnt: *const u64,
    pub(crate) target: u64,
    pub(crate) rcx: *mut HostMemCtx,
    pub(crate) row: *mut SiftColRowC,
    pub(crate) batch_io: *mut *mut SiftColBatchC,
    pub(crate) flush_run_cb: unsafe fn(ctx: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus,
    pub(crate) switch_rcx_cb: unsafe fn(rcx: *mut HostMemCtx) -> *mut HostMemCtx,
    pub(crate) ctx: *mut c_void,
}
pub(crate) unsafe fn sift_rs_colb_spill_finish_drain(
    SiftRsColbSpillFinishDrainArgs {
        ng,
        has_plan,
        chunks,
        files,
        rows_cnt,
        target,
        rcx,
        row,
        batch_io,
        flush_run_cb,
        switch_rcx_cb,
        ctx,
    }: SiftRsColbSpillFinishDrainArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = ng.max(0) as usize;
        for k in 0..n {
            if has_plan {
                let c = *chunks.add(k);
                if !c.is_null() {
                    sift_rs_chunkspool_seal(c.cast())?;
                }
            } else {
                (sift_rs_rowfile_seal(*files.add(k).cast()))?;
            }
        }
        #[cfg(feature = "testing")]
        {
            for k in 0..n {
                let b = if !has_plan {
                    sift_rs_rowfile_bytes(*files.add(k))
                } else {
                    let c = *chunks.add(k);
                    if c.is_null() {
                        0
                    } else {
                        sift_rs_chunkspool_bytes(c.cast())
                    }
                };
                crate::build::SIFT_TEST_COL_SPILL_BYTES.fetch_add(b as i32, Ordering::Relaxed);
                crate::build::SIFT_TEST_COL_SPILL_ROWS
                    .fetch_add((*rows_cnt.add(k)) as i32, Ordering::Relaxed);
            }
        }
        let mut i = 0usize;
        while i < n {
            let (mut rows, mut j) = (0u64, i);
            while j < n && (j == i || rows + *rows_cnt.add(j) <= target) {
                rows += *rows_cnt.add(j);
                j += 1;
            }
            for k in i..j {
                if has_plan {
                    let c = *chunks.add(k);
                    if !c.is_null() {
                        loop {
                            let (mut got, b) = (false, *batch_io);
                            (sift_rs_chunkspool_read_into(c.cast(), b, &mut got))?;
                            if !got {
                                break;
                            }
                            if u64::from((*(*batch_io)).nrows) >= target {
                                host_result!(flush_run_cb(ctx))?;
                            }
                        }
                        crate::root::chunk_spool::close_spool_inner(c.cast())?;
                    }
                } else {
                    let (f, rk) = (*files.add(k), *rows_cnt.add(k));
                    for _ in 0..rk {
                        let old = switch_rcx_cb(rcx);
                        let (mut xmin, mut cmin, mut more) = (0u32, 0u32, false);
                        let st =
                            sift_rs_rowfile_get(f.cast(), row, &mut xmin, &mut cmin, &mut more);
                        let _ = switch_rcx_cb(old);
                        st?;
                        if !more {
                            return Err(SiftError::invariant(
                                "sift_col build: the file of a key range ends before its rows",
                            ));
                        }
                        (host_result!(sift_rs_cbatch_add_ver(*batch_io, row, INVALID_XID, 0)))?;
                        host_mcxt_reset(rcx)?;
                        if u64::from((*(*batch_io)).nrows) >= target {
                            host_result!(flush_run_cb(ctx))?;
                        }
                    }
                    sift_rs_rowfile_close(f.cast())?;
                }
            }
            host_result!(flush_run_cb(ctx))?;
            i = j;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_colb_scope_rollup_bytes(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    segs: &[SiftSegEntry],

    out_bytes: &mut f64,
) -> Result<(), SiftError> {
    unsafe {
        let mut bytes = 0.0f64;
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let seg = cseg_open_impl(index, e, mcxt)?;
            let mut rb = 0.0f64;
            let r = sift_rs_cseg_rollup_bytes(seg, 64, &mut rb);
            let cl = cseg_close_impl(seg);
            r?;
            cl?;
            bytes += rb;
        }
        *out_bytes = bytes;
        Ok(())
    }
}
pub struct SiftRsColbOldCheckSegsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub view: *mut c_void,
    pub sc: *const SiftColSchema,
    pub seg_cx: *mut HostMemCtx,
    pub segs: &'a0 [SiftSegEntry],
    pub track: bool,
    pub key_cut: bool,
    pub cut: *const c_int,
    pub ncut: c_int,
    pub next_xid: u32,
    pub same_leaves_cb: unsafe extern "C" fn(
        seg_sc: *const SiftColSchema,
        idx_sc: *const SiftColSchema,
        view: *mut c_void,
    ) -> bool,
    pub xstamp_ok_cb: unsafe fn(ents: *const SiftSegEntry, n: c_int) -> bool,
    pub in_out: *mut SiftSegEntry,
    pub nin_out: &'a1 mut c_int,
    pub bufs_out: *mut SiftSegEntry,
    pub nbufs_out: &'a2 mut c_int,
    pub rows_out: &'a3 mut u64,
    pub why_out: &'a4 mut *const c_char,
}
impl core::fmt::Debug for SiftRsColbOldCheckSegsArgs<'_, '_, '_, '_, '_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsColbOldCheckSegsArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_colb_old_check_segs(
    SiftRsColbOldCheckSegsArgs {
        view,
        sc,
        seg_cx,
        segs,
        track,
        key_cut,
        cut,
        ncut,
        next_xid,
        same_leaves_cb,
        xstamp_ok_cb,
        in_out,
        nin_out,
        bufs_out,
        nbufs_out,
        rows_out,
        why_out,
    }: SiftRsColbOldCheckSegsArgs<'_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let (mut nin, mut nbufs, mut rows) = (0usize, 0usize, 0u64);
        for e in segs {
            if e.kind == SIFT_SEG_IMMUTABLE {
                *in_out.add(nin) = *e;
                nin += 1;
                rows += e.ndocs;
            } else if e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED {
                let (mut r, mut p) = (0u64, 0u64);
                (sift_rs_cwbuf_summary(view.cast(), e as *const _ as *const _, &mut r, &mut p))?;
                if r > 0 {
                    *bufs_out.add(nbufs) = *e;
                    nbufs += 1;
                    rows += r;
                }
            }
        }
        *nin_out = nin as i32;
        *nbufs_out = nbufs as i32;
        *rows_out = rows;
        let mut why: *const c_char = ptr::null();
        if nin + nbufs == 0 {
            why = c"the index holds no rows".as_ptr();
        }
        for i in 0..nin {
            if !why.is_null() {
                break;
            }
            let e = &*in_out.add(i);
            if (e.flags & SIFT_SEG_SCOPE) != 0 {
                why = c"the index has scope segments".as_ptr();
                break;
            }
            let seg = cseg_open_impl(view.cast(), e, seg_cx)?;
            let mut exact = false;
            let r = (|| -> Result<(), SiftError> {
                if !(same_leaves_cb((*seg).schema, sc, view)) {
                    why = c"the index has other column leaves".as_ptr();
                } else {
                    exact = cseg_kinds_exact_impl(seg)?;
                    if !exact {
                        why = c"a segment does not keep the kinds of its values".as_ptr();
                    }
                }
                Ok(())
            })();
            let cl = cseg_close_impl(seg);
            r?;
            cl?;
            host_mcxt_reset(seg_cx)?;
        }
        if why.is_null() && track {
            for i in 0..nbufs {
                let e = bufs_out.add(i);
                let mut ins = 0u64;
                (sift_rs_cwbuf_inserted_since(view.cast(), e.cast(), sc, next_xid, &mut ins))?;
                if ins > 0 {
                    why = c"a write buffer record does not say who inserted it".as_ptr();
                    break;
                }
            }
        }
        if why.is_null() && track && nin > 0 && !(xstamp_ok_cb(in_out, nin as i32)) {
            why = c"a segment does not say who inserted its rows".as_ptr();
        }
        for i in 0..nin {
            if !why.is_null() {
                break;
            }
            let e = &*in_out.add(i);
            let seg = cseg_open_impl(view.cast(), e, seg_cx)?;
            let (mut st, mut loose) = (false, false);
            let r = sift_rs_colk_streams(&mut st, &seg, 1, cut, ncut, seg_cx, &mut loose);
            let cl = cseg_close_impl(seg);
            r?;
            cl?;
            host_mcxt_reset(seg_cx)?;
            if loose || (key_cut && !st) {
                why = c"the segments are cut by another key".as_ptr();
            }
        }
        *why_out = why;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsColbFormatChooseDetailArgs {
    pub mcxt: *mut HostMemCtx,
    pub os: bool,
    pub has_old: bool,
    pub old_rows: u64,
    pub old_blocks: u32,
    pub old_us: f64,
    pub old_refusal: *const c_char,
    pub has_bt: bool,
    pub bt_name: *const c_char,
    pub bt_reads: f64,
    pub bt_rand_reads: f64,
    pub bt_rand_us: f64,
    pub bt_measured: bool,
    pub bt_us: f64,
    pub participants: c_int,
    pub bt_be_us: f64,
    pub ranges: bool,
    pub heap_priced: bool,
    pub hblks: u32,
    pub heap_mb: f64,
    pub heap_us: f64,
    pub btrees: *const c_char,
    pub sp_leaves: c_int,
}
pub unsafe fn sift_rs_colb_format_choose_detail(
    SiftRsColbFormatChooseDetailArgs {
        mcxt,
        os,
        has_old,
        old_rows,
        old_blocks,
        old_us,
        old_refusal,
        has_bt,
        bt_name,
        bt_reads,
        bt_rand_reads,
        bt_rand_us,
        bt_measured,
        bt_us,
        participants,
        bt_be_us,
        ranges,
        heap_priced,
        hblks,
        heap_mb,
        heap_us,
        btrees,
        sp_leaves,
    }: SiftRsColbFormatChooseDetailArgs,
) -> *mut c_char {
    unsafe {
        use core::fmt::Write;
        let cstr = |p: *const c_char| -> &str {
            if p.is_null() {
                ""
            } else {
                CStr::from_ptr(p).to_str().unwrap_or("")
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
        let dst = host_alloc(mcxt, s.len(), 1, false).cast::<c_char>();
        ptr::copy_nonoverlapping(s.as_ptr().cast::<c_char>(), dst, s.len());
        dst
    }
}
