//! Rust PG leaf wrappers & scan/DV/HF/open orchestration
//! from `f1_pg_scan.c` and `f1_pg_reader.c`.

use crate::leaf::helpers::cpg_out;
use crate::leaf::pg;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::abi::src::SiftColSourceC;
use crate::col::pg_prim::{
    sift_cpg_mcxt_switch, sift_cpg_mem_budget, sift_cpg_palloc, sift_cpg_xid_state,
};
use crate::core::chunk_dec::{
    sift_rs_cchunk_decode, sift_rs_cchunk_decode_codes, sift_rs_cchunk_decode_f8,
    sift_rs_cchunk_decode_sel, sift_rs_cchunk_decode_u32,
};
use crate::core::misc_state::SiftKeyRangeC;
use crate::core::unit_read::{sift_rs_cunit_keys, sift_rs_cunit_row_keys};
use crate::core::{SiftCChunkC, SiftCUnitViewC, SiftColBatchC};
use crate::dml::tomb_dv::CSiftDvRec;
use crate::host::sift_rs_vis_begin;

use crate::leaf::rollup_callbacks::sift_col_segments_opened;
use crate::leaf::segment_callbacks::{
    sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::scan::SiftColVisibilityC;
use crate::scan::source::ops::sift_rs_col_check_access;
use crate::scan::unit::seg::{sift_rs_col_hf_open, sift_rs_segments_pin};
use crate::scan::view_mem::{sift_rs_col_dv_open, sift_rs_scan_view_load};
use crate::scan::{COLO_TABLE, ColCursorC, SiftColDvUnitC};
use crate::seg::SiftColSegmentC;
use crate::seg::core_exports::sift_rs_cseg_close;
use crate::seg::core_exports::sift_rs_cseg_open;
use crate::store::ops::CSiftDirSnapshot;
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::{SiftCDictC, SiftColValueC};
use crate::tomb::iter::{sift_rs_f1_dv_next, sift_rs_f1_tomb_key_begin};
use crate::tomb::verdict::sift_rs_f1_tomb_verdict;
use crate::track::transaction_hooks::sift_r3_trk_xid_is_current;
use sift_pg_base::pg::frame::pg_rs_call;

use crate::leaf::scan_visibility::*;

pub(crate) unsafe fn cchunk_decode_try(
    c: *const SiftCChunkC,
    idx: *const u32,
    m: u32,
    dst: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if idx.is_null() {
        unsafe { sift_rs_cchunk_decode(c, dst, err) }
    } else {
        unsafe { sift_rs_cchunk_decode_sel(c, idx, m, dst, err) }
    }
}

pub(crate) unsafe fn cchunk_decode_lane_try(
    c: &SiftCChunkC,
    lane: c_int,
    ndict: u32,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match lane {
        SIFT_COLL_CODE => unsafe { sift_rs_cchunk_decode_codes(c, ndict, dst.cast(), err) },
        SIFT_COLL_I64 => unsafe { sift_rs_cchunk_decode(c, dst.cast(), err) },
        SIFT_COLL_F64 => unsafe {
            crate::guard::run_ffi(err, || sift_rs_cchunk_decode_f8(c, dst.cast()))
        },
        _ => unsafe { crate::guard::run_ffi(err, || sift_rs_cchunk_decode_u32(c, dst.cast())) },
    }
}

pub(crate) unsafe fn ccodes_below_try(
    codes: *const u32,
    m: u32,
    limit: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::ccodes_below(codes.cast_mut().cast(), u64::from(m), u64::from(limit), err) }.0
}

pub(crate) unsafe fn cdict_match_try(
    d: *mut SiftCDictC,
    op: c_int,
    c_val: *const SiftColValueC,
    lut: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::raw::cdict_match(
            d.cast(),
            i64::from(op),
            c_val.cast_mut().cast(),
            lut.cast(),
            err,
        )
    }
    .0
}

pub(crate) unsafe fn sb_append_try(
    cx: *mut HostMemCtx,
    buf: *mut *mut c_char,
    len: &mut usize,
    cap: &mut usize,
    s: *const c_char,
    slen: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cur_len = *len;
    let cur_cap = *cap;
    let sl = slen as usize;
    let need = cur_len + sl + 1;
    if need > cur_cap {
        let mut ncap = if cur_cap != 0 { cur_cap * 2 } else { 256 };
        while ncap < need {
            ncap *= 2;
        }
        let cur_buf = unsafe { *buf };
        let new_p = if cur_buf.is_null() {
            let mut raw = ptr::null_mut();
            crate::try_status!(unsafe { sift_cpg_palloc(cx, ncap, false, &mut raw, err) });
            raw
        } else {
            let p =
                unsafe { crate::c::sift_host_realloc(cur_buf.cast(), ptr::null_mut(), ncap, err) };
            if p.is_null() {
                return if unsafe { (*err).status } != 0 {
                    SiftStatus::from_u32(unsafe { (*err).status })
                } else {
                    SiftStatus::ErrOom
                };
            }
            p
        };
        unsafe {
            *buf = new_p.cast();
            *cap = ncap;
        }
    }
    let dst = unsafe { *buf };
    if sl > 0 {
        unsafe { ptr::copy_nonoverlapping(s.cast::<u8>(), dst.cast::<u8>().add(cur_len), sl) };
    }
    unsafe {
        *len = cur_len + sl;
        *dst.add(cur_len + sl) = 0;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn cunit_keys_try(
    v: &SiftCUnitViewC,
    sb: u32,
    keys: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::try_status!(unsafe { crate::leaf::segment_callbacks::ensure_keyed_body(v, err) });
    unsafe { sift_rs_cunit_keys(v, sb, keys, err) }
}

pub(crate) unsafe fn cunit_row_keys_try(
    v: &SiftCUnitViewC,
    sb: u32,
    ords: *const u32,
    n: u32,
    keys: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::try_status!(unsafe { crate::leaf::segment_callbacks::ensure_keyed_body(v, err) });
    unsafe { sift_rs_cunit_row_keys(v, sb, ords, n, keys, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cgord_str_order_try(
    a: *const c_char,
    alen: u32,
    b: *const c_char,
    blen: u32,
    collid: u32,
    out: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let call = pg::raw::cgord_str_order(
            a.cast_mut().cast(),
            u64::from(alen),
            b.cast_mut().cast(),
            u64::from(blen),
            u64::from(collid),
            err,
        );
        cpg_out(call, out, |c| c as i64 as c_int)
    }
}

pub(crate) unsafe fn cseg_decode_unit_leaves_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    want: *const bool,
    b: *mut SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::raw::cseg_decode_unit_leaves(seg, u64::from(u), want.cast_mut().cast(), b.cast(), err)
    }
    .0
}

pub(crate) unsafe fn cache_create_in_try(
    parent: *mut HostMemCtx,
    name: *const c_char,
    out: &mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let call =
        unsafe { pg::raw::cache_create_context_in(parent.cast(), name.cast_mut().cast(), err) };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, out, |c| c as usize as *mut HostMemCtx) }
}

pub(crate) unsafe fn gkept_fail_hook_try(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::test_order_fail(err) }.0
}

pub(crate) unsafe fn check_access_try(
    heap: *mut HostRel,
    flags: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::raw::pg_class_aclcheck(heap.cast(), u64::from(flags), err) }.0
}

pub(crate) unsafe fn dv_unit_cb_rs(
    base: *mut c_void,
    seg_p: *mut c_void,
    u: u32,
) -> *const SiftColDvUnitC {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let o = &mut *base.cast::<ColDvOvC>();
        let seg = &*seg_p.cast::<SiftColSegmentC>();
        if o.cur_gen != seg.entry.seg_gen || o.cur_unit != u {
            let out_err_ptr: *const SiftColDvUnitC = ptr::null();
            let src = &mut *o.src;
            let log = src.hflog;
            let n = (*seg.sbdir.add(u as usize)).nrows;
            let nw = n.div_ceil(64) as usize;
            let bits = o.scratch;
            ptr::write_bytes(bits, 0, nw);
            let mut ch = [0u8; 64];
            let lq = pg::dvecs(log, ch.as_mut_ptr().cast());
            let log_gen = lq.2;
            if log_gen != src.hfgen {
                src.hf = -1;
            } else {
                pg_rs_call(seg.index, |eb| {
                    let mut w = [0u8; 256];
                    crate::try_status!(sift_rs_f1_tomb_key_begin(
                        w.as_mut_ptr().cast(),
                        log.cast(),
                        dv_key(seg.entry.seg_gen, u),
                        o.walk_cx,
                        eb,
                    ));
                    let mut got = false;
                    loop {
                        let st = crate::guard::run_ffi(eb, || {
                            sift_rs_f1_dv_next(w.as_mut_ptr().cast(), o.rec.cast(), &mut got)
                        });
                        if st != SiftStatus::Ok {
                            sift_tomb_key_end(w.as_mut_ptr().cast());
                            return st;
                        }
                        if !got {
                            break;
                        }
                        let r = &*o.rec;
                        if r.generation != seg.entry.seg_gen || r.desc.part != u {
                            continue;
                        }
                        let dels = if r.xid == o.memo_xid && !sift_r3_trk_xid_is_current(r.xid) {
                            o.memo_deletes
                        } else {
                            let head = sift_abi::ffi::CSiftTomb {
                                key: 0,
                                xid: r.xid,
                                cid: r.cid,
                                succ: 0,
                                kind: SIFT_TOMB_DELETE as u16,
                                flags: 0,
                                seq: 0,
                            };
                            let mut v = 0i32;
                            let st = crate::guard::run_ffi(eb, || {
                                sift_rs_f1_tomb_verdict(src.snap, &head, &mut v)
                            });
                            if st != SiftStatus::Ok {
                                sift_tomb_key_end(w.as_mut_ptr().cast());
                                return st;
                            }
                            if v == SIFT_TOMB_UNKNOWN {
                                sift_tomb_key_end(w.as_mut_ptr().cast());
                                let q = pg::index_state(src.index.cast());
                                let nm = core::ffi::CStr::from_ptr(q.3.cast()).to_string_lossy();
                                let msg = CString::new(format!(
                                    "a deletion record of index \"{nm}\" names a transaction that the commit log no longer holds"
                                ))
                                .unwrap_or_default();

                                return pg::raw::damage_relation(
                                    msg.as_ptr(),
                                    src.index,
                                    c"VACUUM the table to fold it, or REINDEX.".as_ptr(),
                                    eb,
                                )
                                .0;
                            }
                            o.memo_xid = r.xid;
                            o.memo_deletes = v == B3_TOMB_DELETES;
                            o.memo_deletes
                        };
                        if !dels {
                            continue;
                        }
                        if r.desc.row_lo + r.desc.span > n {
                            sift_tomb_key_end(w.as_mut_ptr().cast());
                            let q = pg::index_state(seg.index.cast());
                            let nm = core::ffi::CStr::from_ptr(q.3.cast()).to_string_lossy();
                            let msg = CString::new(format!(
                                "sift_col: a deletion record of index \"{nm}\" names rows past unit {u} of segment {}",
                                seg.entry.seg_gen
                            ))
                            .unwrap_or_default();

                            return pg::raw::damage_data(msg.as_ptr(), seg.index, eb).0;
                        }
                        sift_dv_or_bits(o.rec, bits);
                    }
                    sift_tomb_key_end(w.as_mut_ptr().cast());
                    crate::execution_kernels::sift_r3_mcxt_reset(o.walk_cx);
                    SiftStatus::Ok
                });
            }
            let mut ndead = 0u32;
            for i in 0..nw {
                ndead += (*bits.add(i)).count_ones();
            }
            o.cur_gen = seg.entry.seg_gen;
            o.cur_unit = u;
            o.cur_val = SiftColDvUnitC {
                ndead,
                bits: if ndead > 0 { bits } else { ptr::null() },
            };
            if ndead > 0 {
                sift_col_marks_note(
                    src.index,
                    log_gen,
                    (COL_DV_UNIT_PRICE as u64) + u64::from(ndead) * (COL_DV_ROW_PRICE as u64),
                );
            }

            pg_rs_call(ptr::null_mut(), |eb| {
                sift_r3_mem_assert_within(&mut o.mt, eb)
            });

            let _ = out_err_ptr;
        }
        if o.cur_val.ndead > 0 {
            &raw const o.cur_val
        } else {
            ptr::null()
        }
    }
}

pub(crate) unsafe fn dvec_open_try(src_p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let src = &mut *src_p.cast::<SiftColSourceC>();
        let mut skip = src.hflog.is_null();
        if !skip {
            let mut ch = [0u8; 64];

            let dvecs = pg::dvecs(src.hflog, ch.as_mut_ptr().cast()).0;
            skip = dvecs == 0 || hf_ignore_tombs();
        }
        if skip {
            return SiftStatus::Ok;
        }

        let dv_oldest = pg::dv_oldest(src.hflog);
        if xid_is_normal(dv_oldest) {
            let xs = sift_cpg_xid_state(dv_oldest);
            if xs == SIFT_XID_UNKNOWN {
                src.hf = -1;
                return SiftStatus::Ok;
            }
        }
        let mut raw = ptr::null_mut();
        let st = sift_cpg_palloc(src.mcxt, size_of::<ColDvOvC>(), true, &mut raw, err);
        sift_pg_base::try_status!(st);
        let o = &mut *raw.cast::<ColDvOvC>();
        o.cx = match crate::leaf::helpers::cpg_mcxt_create_child(
            src.mcxt,
            c"sift_col deletion records",
            false,
            err,
        ) {
            Ok(cx) => cx,
            Err(st) => return st,
        };
        o.walk_cx = match crate::leaf::helpers::cpg_mcxt_create_child(
            o.cx,
            c"sift_col deletion walk",
            false,
            err,
        ) {
            Ok(cx) => cx,
            Err(st) => return st,
        };
        let budget = sift_cpg_mem_budget(1, 1, 1);
        let st = sift_r3_mem_init_sub(&mut o.mt, c"col_dv_overlay".as_ptr(), o.cx, budget, err);
        sift_pg_base::try_status!(st);
        crate::try_status!(sift_cpg_palloc(
            o.cx,
            size_of::<CSiftDvRec>(),
            false,
            (&raw mut o.rec).cast(),
            err,
        ));
        crate::try_status!(sift_cpg_palloc(
            o.cx,
            SIFT_COL_NWORDS_MAX * size_of::<u64>(),
            false,
            (&raw mut o.scratch).cast(),
            err,
        ));

        o.unit_fn = pg::c_dvec_open_try() as *const c_void;
        o.src = src;
        for i in 0..(src.nseg.max(0) as usize) {
            let seg = (*src.seg.add(i)).seg;
            (*seg).dv = (&raw mut o.unit_fn).cast();
        }
        src.dvov = raw;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn vis_filter_page_try(
    v: *const SiftColVisibilityC,
    blk: u32,
    om: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::filter_page(v.cast_mut().cast(), u64::from(blk), om.cast()) }.map(|_| ())
}

pub(crate) unsafe fn vis_stream_try(
    v: *const SiftColVisibilityC,
    next: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    nextarg: *mut c_void,
    whole: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::stream(
            v.cast_mut().cast(),
            next.map_or(ptr::null_mut(), |f| f as *mut c_void),
            nextarg,
            whole,
        )
    }
    .map(|_| ())
}

#[inline]
pub(crate) unsafe fn vis_counters_call(v: *const SiftColVisibilityC, hp: *mut i64) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { pg::raw::counters(v.cast_mut().cast(), hp.cast(), &mut eb).0 };
}

unsafe fn col_source_alloc_rs(
    heap: *mut HostRel,
    store: *mut c_void,
    schema: *const SiftColSchema,
    mcxt: *mut HostMemCtx,
    flags: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut SiftColSourceC, SiftStatus> {
    let (st, c) = unsafe {
        pg::raw::memory_context_alloc_aligned(
            mcxt.cast(),
            heap.cast(),
            store,
            u64::from(flags),
            schema.cast_mut().cast(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(c as usize as *mut SiftColSourceC)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn open_table_pg_try(
    rel: *mut HostRel,
    schema: *const SiftColSchema,
    dir: *mut c_void,
    layouts: *const *const SiftColSchema,
    vis: *const SiftColVisibilityC,
    heap_sbs: u32,
    mcxt: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let src_ptr = match col_source_alloc_rs(
            rel,
            rel.cast(),
            schema,
            mcxt,
            SIFT_COLO_NOWBUF | SIFT_COLO_NOCHECKS | COLO_TABLE,
            err,
        ) {
            Ok(p) => p,
            Err(st) => return st,
        };
        let old = sift_cpg_mcxt_switch(mcxt);
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs(dir, &mut nsegs);
        let shash = (*schema).hash;
        let mut nseg = 0usize;
        for (i, e) in sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize)
            .iter()
            .enumerate()
        {
            let lay = *layouts.add(i);
            if e.kind == SIFT_SEG_IMMUTABLE
                && (e.flags & SIFT_SEG_SCOPE) == 0
                && (*lay).hash == shash
            {
                nseg += 1;
            }
        }
        let src = &mut *src_ptr;
        src.dir = dir.cast();
        let mut seg_raw = ptr::null_mut();
        let st = sift_cpg_palloc(
            ptr::null_mut(),
            nseg.max(1) * size_of::<ColCursorC>(),
            true,
            &mut seg_raw,
            err,
        );
        if st != SiftStatus::Ok {
            sift_cpg_mcxt_switch(old);
            return st;
        }
        src.seg = seg_raw.cast();
        for (i, e) in sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize)
            .iter()
            .enumerate()
        {
            let lay = *layouts.add(i);
            if e.kind == SIFT_SEG_IMMUTABLE
                && (e.flags & SIFT_SEG_SCOPE) == 0
                && (*lay).hash == shash
            {
                let mut seg_p = ptr::null_mut();
                let st = sift_rs_cseg_open(rel, e, mcxt, &mut seg_p, err);
                if st != SiftStatus::Ok {
                    sift_cpg_mcxt_switch(old);
                    return st;
                }
                if (*(*seg_p).schema).hash != shash {
                    sift_cpg_mcxt_switch(old);
                    return
                    invariant_fail_try(
                        c"sift_table: a segment holds another layout than its directory entry names".as_ptr(),
                        err,
                    )
                ;
                }
                (*src.seg.add(src.nseg as usize)).seg = seg_p;
                src.nseg += 1;
            }
        }
        sift_col_segments_opened += i64::from(src.nseg);
        src.visibility = *vis;
        src.heap_sbs = heap_sbs;
        src.cnt.segments = src.nseg as u64;

        sift_cpg_mcxt_switch(old);
        *out = src_ptr.cast();

        SiftStatus::Ok
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn open_pg_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    snapshot: *mut sift_abi::HostSnap,
    mcxt: *mut HostMemCtx,
    flags: u32,
    view: *const c_void,
    mut keys: *const SiftKeyRangeC,
    out: *mut *mut crate::abi::src::SiftColSourceC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let schema = crate::pg_value!(unsafe { pg::raw::buffer_schema(index, err) }).cast();
    let old = unsafe { sift_cpg_mcxt_switch(mcxt) };
    let src_ptr = match unsafe { col_source_alloc_rs(heap, index.cast(), schema, mcxt, flags, err) }
    {
        Ok(p) => p,
        Err(st) => {
            unsafe { sift_cpg_mcxt_switch(old) };
            return st;
        }
    };
    let src = unsafe { &mut *src_ptr };
    let tq = unsafe { pg::isolation_flags() };
    let is_ser = tq.0 != 0;
    if tq.4 {
        keys = ptr::null();
    }
    let st = (|| -> SiftStatus {
        if (flags & SIFT_COLO_NOCHECKS) == 0 {
            crate::try_status!(unsafe { sift_rs_col_check_access(heap, flags, err) });
        }
        if is_ser {
            crate::pg_value!(unsafe { pg::raw::predicate_lock_relation(heap, snapshot, err) });
        }
        if (flags & SIFT_COLO_SNAP_HELD) != 0 {
            src.snap = snapshot;
        } else {
            let sc = crate::pg_value!(unsafe { pg::raw::register_snapshot(snapshot, err) });
            src.snap = sc;
        }
        let mut leader_end = false;
        crate::try_status!(unsafe {
            crate::guard::run_ffi(err, || {
                sift_rs_scan_view_load(src_ptr.cast(), heap, view, keys, &mut leader_end)
            })
        });
        crate::try_status!(unsafe { sift_rs_segments_pin(src_ptr, flags, err) });
        let dir_ref = unsafe { &*src.dir.cast::<CSiftDirSnapshot>() };
        let meta_flags = u32::from_ne_bytes([
            dir_ref.meta[20],
            dir_ref.meta[21],
            dir_ref.meta[22],
            dir_ref.meta[23],
        ]);
        crate::pg_value!(unsafe {
            pg::raw::quarantine_net(index.cast(), u64::from(meta_flags), err)
        });
        crate::try_status!(unsafe { sift_rs_col_hf_open(src_ptr.cast(), err) });
        #[cfg(feature = "testing")]
        crate::pg_value!(unsafe { pg::raw::open_gate(err) });
        let dc = crate::pg_value!(unsafe {
            pg::raw::lane_layout_error(false, src.dir.cast(), u64::from((*src.schema).hash), err)
        });
        if (meta_flags & SIFT_COL_META_FLAG) == 0 || dc != 0 {
            return unsafe { pg::raw::lane_layout_error(true, index.cast(), 0, err).0 };
        }
        let mut nsegs = 0;
        let segs = unsafe { sift_r3_dir_segs(src.dir.cast(), &mut nsegs) };
        let mut seg_raw = ptr::null_mut();
        crate::try_status!(unsafe {
            sift_cpg_palloc(
                ptr::null_mut(),
                (nsegs.max(1) as usize) * size_of::<ColCursorC>(),
                true,
                &mut seg_raw,
                err,
            )
        });
        src.seg = seg_raw.cast();
        for e in unsafe { sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) } {
            if e.kind == SIFT_SEG_IMMUTABLE {
                let mut seg_p = ptr::null_mut();
                crate::try_status!(unsafe { sift_rs_cseg_open(index, e, mcxt, &mut seg_p, err) });
                unsafe { (*src.seg.add(src.nseg as usize)).seg = seg_p };
                src.nseg += 1;
            }
        }
        unsafe { sift_col_segments_opened += i64::from(src.nseg) };
        crate::try_status!(unsafe {
            crate::guard::run_ffi(err, || sift_rs_col_dv_open(src_ptr.cast()))
        });
        let s =
            unsafe { sift_rs_vis_begin(&raw mut src.vis, heap, snapshot, ptr::null_mut(), 0, err) };
        if s != SiftStatus::Ok {
            return s;
        }
        jitter();
        unsafe { pg::vis(src_ptr.cast()) };
        if !leader_end {
            for i in 0..(src.nseg.max(0) as usize) {
                let seg = unsafe { &*(*src.seg.add(i)).seg };
                if unsafe { cseg_keyed((&raw const seg.entry).cast()) } && seg.nsb > 0 {
                    let last_id = unsafe { (*seg.sbdir.add((seg.nsb - 1) as usize)).id };
                    src.heap_sbs = src.heap_sbs.max(last_id + 1);
                }
            }
        }
        src.cnt.segments = src.nseg as u64;
        SiftStatus::Ok
    })();
    unsafe { sift_cpg_mcxt_switch(old) };
    if st == SiftStatus::Ok {
        unsafe { *out = src_ptr };
    }
    st
}

pub(crate) unsafe fn close_pg_try(
    src_p: *mut crate::abi::src::SiftColSourceC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let src = unsafe { &mut *src_p };
    for i in 0..(src.nseg.max(0) as usize) {
        let seg = unsafe { (*src.seg.add(i)).seg };
        crate::try_status!(unsafe { sift_rs_cseg_close(seg, err) });
    }
    if (src.flags & COLO_TABLE) == 0 {
        crate::pg_value!(unsafe { pg::raw::maint_release_buffer(i64::from(src.dirbuf), err) });
        crate::pg_value!(unsafe { pg::raw::vis_end(src_p, err) });
        if (src.flags & SIFT_COLO_SNAP_HELD) == 0 {
            crate::pg_value!(unsafe { pg::raw::unregister_snapshot(src.snap, err) });
        }
    }
    SiftStatus::Ok
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn paranoid_report(
    src: *mut crate::abi::src::SiftColSourceC,
    cu: *const crate::scan::ColUnitC,
    blk: u32,
    off: u16,
) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        pg::raw::paranoid_read(
            src,
            cu.cast_mut().cast(),
            u64::from(blk),
            u64::from(off),
            &mut eb,
        )
        .0
    };
}
