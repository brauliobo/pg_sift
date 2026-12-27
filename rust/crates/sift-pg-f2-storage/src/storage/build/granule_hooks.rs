//! Direct Rust replacements for ping-pong and orchestration C hooks formerly in
//! `f2_storage_pg_xform.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::col::{
    SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT,
    SIFT_COL_CMP_ICONTAINS, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
    SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL, SIFT_COL_CMP_PREFIX,
    SIFT_COL_CMP_SUFFIX,
};
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::hash::SIFT_FIB64;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::{
    CColIn, CColPred, CGranuleDesc, CRowVer, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_GRANULE_ROWS,
    pg_alloc, sift_f2d_part_read_sec_try, sift_f2d_part_section,
};
use crate::f2::storage::abi::granule::{CChunkRef, CGranuleIn, CGranuleView, CStringInfoData};
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartSpec, CSiftRowBuf};
use crate::f2::storage::l0::ops::shard_dir::{CL0PageIO, CL0ScanVisitor};
use crate::f2::storage::meta::key_marks::{SiftKeyMarksC, sift_key_marks_open};
use crate::f2::storage::meta::stats::{
    SiftColStatsC, sift_col_stats_bytes_per_row, sift_col_stats_get, sift_col_stats_granule,
    sift_col_stats_nulls, sift_col_stats_pass_prior,
};
use crate::f2::storage::part::marks::CKeySpec;
use crate::host::{SiftAdaptiveFilter, SiftConjunctInit, sift_afilt_reset, sift_cost_class_ns};

use crate::f2::storage::l0::uniq::{
    sift_fmix64, uniq_bloom_nblocks, uniq_bloom_put, uniq_bloom_tag,
};

use crate::f2::storage::abi::consts::SEC_KEY_MARKS;
const SIFT_LF_COLD_LEVEL: u8 = 2;
const SIFT_LF_EXT_REMOTE: u8 = 1 << 0;
use crate::f2::storage::abi::consts::{
    SIFT_L0_BATCH_HDR_SIZE, SIFT_PARTHDR_VERSION_2_3, SIFT_UNIQ_FILTER_MAGIC,
    SIFT_UNIQ_FILTER_VERSION,
};

use crate::f2::consts::SIFT_UNIQ_BLOOM_PROBES;
const SIFT_UNIQ_BLOOM_BPK: u32 = 8;
use crate::f2::storage::abi::consts::SIFT_UNIQ_BLOOM_BLOCK_BITS;

use crate::f2::consts::SIFT_UNIQ_BLOOM_BLOCK_BYTES;
const SIFT_UNIQ_FILTER_MAX_ROWS: u64 = 1_048_576;
use crate::f2::storage::abi::consts::INDEX_MAX_KEYS;

#[repr(C)]
struct W5KeyMarksCache {
    blob: *mut c_void,
    km: SiftKeyMarksC,
}

#[repr(C)]
struct CL0BatchKeyHeader {
    nrows: u32,
    bytes: u32,
    xmin: u32,
    cmin: u32,
    key_lo: [u8; SIFT_BOUND_BYTES],
    key_hi: [u8; SIFT_BOUND_BYTES],
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CUniqFilterHdr {
    pub magic: u32,
    pub version: u16,
    pub nprobes: u8,
    pub flags: u8,
    pub nblocks: u32,
    pub nkeys: u32,
}

#[repr(C)]
struct CUniqFilterPgInfo {
    nkey_cols: c_int,
    nulls_not_distinct: bool,
    need_scratch: bool,
    leaf: [c_int; INDEX_MAX_KEYS],
    lanes: [c_int; INDEX_MAX_KEYS],
    is_numeric: [bool; INDEX_MAX_KEYS],
    pg_ctx: *mut c_void,
}

struct UniqFilterBuild {
    info: CUniqFilterPgInfo,
    scratch: *mut HostMemCtx,
    aborted: bool,
    nblocks: u32,
    nkeys: u32,
    max_keys: u32,
    buf: *mut u8,
    words: *mut u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CColValueFull {
    v_bits: u64,
    len: u32,
    _pad0: u32,
    lo: i64,
    isnull: bool,
    overflow: bool,
    _pad1: [u8; 6],
    xp: *const c_char,
    xplen: u32,
    tag: u8,
    _pad2: [u8; 3],
}
const _: () = assert!(core::mem::size_of::<CColValueFull>() == 48);

use crate::f2::storage::root::stor_pg::{
    sift_f2d_make_strinfo_bytes_try, sift_f2d_uniq_filter_pg_hash_try,
    sift_f2d_uniq_filter_pg_init_try,
};

#[inline]
fn set_err_msg(err: *mut SiftErrBuf, status: SiftStatus, msg: &str) -> SiftStatus {
    if !err.is_null() {
        let bytes = msg.as_bytes();
        let n = bytes.len().min(255);
        unsafe {
            (*err).status = status as u32;
            (*err).msg_len = n as u32;
            ptr::copy_nonoverlapping(bytes.as_ptr(), (*err).msg.as_mut_ptr(), n);
            *(*err).msg.as_mut_ptr().add(n) = 0;
        }
    }
    status
}

/* ---- Marks hooks ---- */

pub unsafe fn sift_f2d_part_key_marks_load_try(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    spec: *const CKeySpec,
    km_out: *mut *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *km_out = ptr::null();
        let p = &mut *part;
        if p.key_marks_read {
            if !p.key_marks.is_null() {
                *km_out = ptr::addr_of!((*p.key_marks.cast::<W5KeyMarksCache>()).km).cast();
            }
            return SiftStatus::Ok;
        }
        p.key_marks_read = true;
        if sift_f2d_part_section(part, SEC_KEY_MARKS).is_null() {
            return SiftStatus::Ok;
        }
        let part_cx = sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx(part.cast());
        let old = crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current();
        crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(part_cx);
        let cache = pg_alloc(part_cx, core::mem::size_of::<W5KeyMarksCache>(), true)
            .cast::<W5KeyMarksCache>();
        let mut len = 0u64;
        let mut blob = ptr::null_mut();
        let st = sift_f2d_part_read_sec_try(rel, part, SEC_KEY_MARKS, &mut len, &mut blob, err);
        crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(old);
        sift_pg_base::try_status!(st);
        if cache.is_null() {
            return SiftStatus::ErrOom;
        }
        (*cache).blob = blob;
        let emsg = sift_key_marks_open(
            blob,
            len,
            spec.cast(),
            p.hdr.ngranules,
            ptr::addr_of_mut!((*cache).km),
        );
        if !emsg.is_null() {
            let s = CStr::from_ptr(emsg).to_str().unwrap_or("corrupt key marks");
            return set_err_msg(err, SiftStatus::ErrCorruptIndex, &format!("{s}."));
        }
        p.key_marks = cache.cast();
        *km_out = ptr::addr_of!((*cache).km).cast();
        SiftStatus::Ok
    }
}

#[inline]
pub unsafe fn sift_f2d_col_stats_granule(
    b: *mut c_void,
    c: c_int,
    nrows: c_int,
    nnull: u32,
    cref: *const c_void,
) {
    let r = unsafe { &*cref.cast::<CChunkRef>() };
    let cls = crate::f2::manifest::core_walk_meta::sift_rs_f2_codec_class(r.enc) as u8;
    unsafe { sift_col_stats_granule(b.cast(), c, nrows as u32, nnull, r.len, r.enc, cls) };
}

#[inline]
fn w5_cost_class(enc: u16) -> c_int {
    match enc {
        9 | 4 | 24 => 0,       // ALL_NULL, INT_CONST, KEY_PRESENT -> CONST
        10 => 1,               // BOOL_BITS
        15 => 2,               // RLE
        5 | 2 => 3,            // DICT_CODE, INT_FOR -> DICT_BITSET
        3 => 4,                // INT_DELTA -> DELTA
        21 => 6,               // STR_FSST -> FSST
        6 | 22 | 18 | 26 => 8, // STR_INLINE/BLOCK/VIEW/PROMO -> STR_BLOCK
        _ => 5,                // NUM64
    }
}

#[inline]
fn pred_prior_shape(op: i32) -> c_int {
    if op == SIFT_COL_CMP_EQ as i32 || op == SIFT_COL_CMP_IN as i32 {
        0 // SIFT_PS_EQ
    } else if op == SIFT_COL_CMP_LT as i32
        || op == SIFT_COL_CMP_LE as i32
        || op == SIFT_COL_CMP_GT as i32
        || op == SIFT_COL_CMP_GE as i32
        || op == SIFT_COL_CMP_PREFIX as i32
    {
        1 // SIFT_PS_RANGE
    } else if op == SIFT_COL_CMP_ISNULL as i32 {
        2 // SIFT_PS_ISNULL
    } else if op == SIFT_COL_CMP_NOTNULL as i32 {
        3 // SIFT_PS_NOTNULL
    } else if op == SIFT_COL_CMP_CONTAINS as i32
        || op == SIFT_COL_CMP_ICONTAINS as i32
        || op == SIFT_COL_CMP_SUFFIX as i32
    {
        4 // SIFT_PS_SUBSTRING
    } else {
        let _ = (SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTIN);
        5 // SIFT_PS_OTHER
    }
}

pub unsafe fn sift_f2d_seed_filter_apply_try(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    d: *const c_void,
    preds: *const CColPred,
    npreds: c_int,
    af: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let dr = unsafe { &*d.cast::<CSiftPartDesc>() };
    let afr = unsafe { &mut *af.cast::<SiftAdaptiveFilter>() };
    afr.io_cold = dr.level >= SIFT_LF_COLD_LEVEL || (dr.ext_flags & SIFT_LF_EXT_REMOTE) != 0;
    if afr.granules_seen != 0 || npreds <= 0 {
        return SiftStatus::Ok;
    }
    let mut cs: SiftColStatsC = unsafe { zeroed() };
    let mut ok = false;
    let st = unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::storage::part::marks::sift_rs_part_col_stats(
                rel,
                part,
                ptr::addr_of_mut!(cs).cast(),
                &mut ok,
            )
        })
    };
    if st != SiftStatus::Ok || !ok {
        return st;
    }
    let part_nrows = unsafe { (*part).hdr.nrows };
    let mut init = Vec::with_capacity(npreds as usize);
    for (k, pk) in unsafe { sift_pg_base::guard::opt_slice(preds, npreds as usize) }
        .iter()
        .enumerate()
    {
        let st_k = unsafe { &*afr.st.add(k) };
        let pst = unsafe { sift_col_stats_get(&cs, pk.col) };
        let nulls = unsafe { sift_col_stats_nulls(&cs, pk.col) };
        let pass_prior =
            sift_col_stats_pass_prior(&pst, part_nrows, nulls, pred_prior_shape(pk.op), pk.nvals);
        let cpu = st_k
            .cpu
            .max(sift_cost_class_ns(w5_cost_class(pst.dominant_enc)));
        let io = sift_col_stats_bytes_per_row(&pst, part_nrows);
        init.push(SiftConjunctInit {
            col: pk.col,
            barrier_group: st_k.barrier_group,
            pass_prior,
            cpu_ns_row: cpu,
            io_bytes_row: io,
        });
    }
    unsafe { sift_afilt_reset(afr, init.as_ptr(), afr.io_cold) };
    SiftStatus::Ok
}

/* ---- Batch codec hooks ---- */

pub unsafe fn sift_f2d_encode_granule_batch_try(
    rb: *const crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    from: c_int,
    to_in: c_int,
    to_out: &mut c_int,
    si_out: &mut *mut c_void,
    wide_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *wide_out = false;
        let rbr = &*rb.cast::<CSiftRowBuf>();
        let ncols = rbr.ncols.max(0) as usize;
        let mut cols: Vec<CColIn> = vec![zeroed(); ncols.max(1)];
        let mut gcols: Vec<CColIn> = vec![zeroed(); ncols.max(1)];
        let mut spec: CSiftPartSpec = zeroed();
        spec.ncols = rbr.ncols;
        let all = crate::f2::storage::l0::rowbuf::sift_rowbuf_rows(
            rb.cast_mut().cast(),
            cols.as_mut_ptr(),
            ptr::addr_of!(spec).cast(),
        );
        let mut room = 0;
        let st = crate::guard::run_ffi(err, || {
            crate::f2::storage::granule::part::sift_r3_rows_granule_len(
                ptr::addr_of!(all).cast(),
                from,
                &mut room,
            )
        });
        sift_pg_base::try_status!(st);
        let to = to_in.min(from + room);
        let all_cols = all.cols;
        for c in 0..ncols {
            let col = all_cols.add(c);
            let g1 = (*col).group1;
            let slice_from = if g1 > 0 {
                *(*all_cols.add(usize::from(g1 - 1))).eoff.add(from as usize) as c_int
            } else {
                from
            };
            gcols[c] = crate::f2::storage::granule::core::sift_colin_slice(col, slice_from);
        }
        let mut gi: CGranuleIn = zeroed();
        gi.nrows = to - from;
        gi.ncols = rbr.ncols;
        gi.tid = rbr.tid.add(from as usize);
        gi.cols = gcols.as_ptr();
        let mut wide = false;
        let st = crate::guard::run_ffi(err, || {
            crate::f2::storage::granule::put::sift_rs_granule_has_wide_str(&gi, &mut wide)
        });
        sift_pg_base::try_status!(st);
        if wide {
            *wide_out = true;
            return SiftStatus::Ok;
        }
        let zeros = [0u8; SIFT_L0_BATCH_HDR_SIZE];
        let mut s = ptr::null_mut();
        let st = sift_f2d_make_strinfo_bytes_try(
            zeros.as_ptr(),
            SIFT_L0_BATCH_HDR_SIZE as c_int,
            &mut s,
            err,
        );
        sift_pg_base::try_status!(st);
        let mut gdesc = CGranuleDesc::default();
        let st = crate::f2::storage::granule::put::sift_rs_granule_encode(
            s.cast::<CStringInfoData>(),
            &gi,
            &mut gdesc,
            err,
        );
        if st != SiftStatus::Ok {
            return st;
        }

        let mut lo = *rbr.keys.add(from as usize);
        let mut hi = lo;
        for r in (from + 1)..to {
            let kr = *rbr.keys.add(r as usize);
            if kr < lo {
                lo = kr;
            }
            if kr > hi {
                hi = kr;
            }
        }
        let sid = &*s.cast::<CStringInfoData>();
        let h = &mut *sid.data.cast::<CL0BatchKeyHeader>();
        h.nrows = (to - from) as u32;
        h.bytes = sid.len as u32;
        h.xmin = *rbr.xmin.add(from as usize);
        h.cmin = *rbr.cmin.add(from as usize);
        h.key_lo = lo;
        h.key_hi = hi;
        *to_out = to;
        *si_out = s;

        SiftStatus::Ok
    }
}

unsafe fn open_l0_granule_batch(
    _rel: *mut c_void,
    b: *const u8,
    v_out: &mut CGranuleView,
    err: *mut SiftErrBuf,
) -> Result<(u32, u32, u32), SiftStatus> {
    let hdr = unsafe { &*b.cast::<CL0BatchKeyHeader>() };
    let st = unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::storage::granule::core::sift_rs_granule_open(
                b.add(SIFT_L0_BATCH_HDR_SIZE).cast(),
                hdr.bytes.saturating_sub(SIFT_L0_BATCH_HDR_SIZE as u32),
                ptr::null(),
                v_out,
            )
        })
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let vnrows = u32::from(unsafe { (*v_out.hdr).nrows });
    if vnrows != hdr.nrows {
        return Err(set_err_msg(
            err,
            SiftStatus::ErrCorruptData,
            &format!(
                "sift: a slab batch of {} rows holds a granule of {}",
                hdr.nrows, vnrows
            ),
        ));
    }
    Ok((hdr.nrows, hdr.xmin, hdr.cmin))
}

pub unsafe fn sift_f2d_l0_decode_granule_batch_try(
    rel: *mut HostRel,
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    b: *const u8,
    tid: u64,
    want_cols: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut v: CGranuleView = zeroed();
        let (nrows, xmin, cmin) = match open_l0_granule_batch(rel.cast(), b, &mut v, err) {
            Ok(x) => x,
            Err(st) => return st,
        };
        if tid != 0 {
            let mut tids = [0u64; SIFT_GRANULE_ROWS];
            let st = crate::guard::run_ffi(err, || {
                crate::f2::storage::granule::core::sift_rs_granule_tids_head(
                    &v,
                    nrows as c_int,
                    tids.as_mut_ptr(),
                )
            });
            sift_pg_base::try_status!(st);
            let mut r = 0usize;
            while r < nrows as usize && tids[r] != tid {
                r += 1;
            }
            if r < nrows as usize {
                let mut vers = vec![CRowVer { xmin: 0, cmin: 0 }; r + 1];
                vers[r] = CRowVer { xmin, cmin };
                return crate::guard::run_ffi(err, || {
                    crate::f2::storage::l0::rowbuf::sift_r3_rowbuf_add_granule_ex(
                        rb.cast(),
                        ptr::addr_of!(v),
                        vers.as_ptr(),
                        spec.cast(),
                        ptr::null(),
                        ptr::null(),
                        r as c_int,
                        (r + 1) as c_int,
                        ptr::null(),
                    )
                });
            }
            return SiftStatus::Ok;
        }
        if !want_cols.is_null() {
            return crate::guard::run_ffi(err, || {
                crate::f2::storage::l0::rowbuf::sift_r3_rowbuf_add_granule_ex(
                    rb.cast(),
                    ptr::addr_of!(v),
                    ptr::null(),
                    spec.cast(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    nrows as c_int,
                    want_cols,
                )
            });
        }
        let vers = vec![CRowVer { xmin, cmin }; nrows as usize];

        crate::guard::run_ffi(err, || {
            crate::f2::storage::l0::rowbuf::sift_r3_rowbuf_add_granule_ex(
                rb.cast(),
                ptr::addr_of!(v),
                vers.as_ptr(),
                spec.cast(),
                ptr::null(),
                ptr::null(),
                0,
                nrows as c_int,
                ptr::null(),
            )
        })
    }
}

pub unsafe fn sift_f2d_l0_granule_batch_tids_try(
    rel: *mut HostRel,
    b: *const u8,
    tids: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut v: CGranuleView = unsafe { zeroed() };
    let (nrows, _, _) = match unsafe { open_l0_granule_batch(rel.cast(), b, &mut v, err) } {
        Ok(x) => x,
        Err(st) => return st,
    };
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::storage::granule::core::sift_rs_granule_tids_head(&v, nrows as c_int, tids)
        })
    }
}

/* ---- L0 dir release hook ---- */

struct W5RelPages {
    io: *const CL0PageIO,
    blocks: [u32; 128],
    n: c_int,
}

unsafe extern "C" fn w5_rel_page(ctx: *mut c_void, blk: u32) {
    let r = unsafe { &mut *ctx.cast::<W5RelPages>() };
    r.blocks[r.n as usize] = blk;
    r.n += 1;
    if r.n as usize == r.blocks.len() {
        let io = unsafe { &*r.io };
        if let Some(rel_fn) = io.release {
            unsafe { rel_fn(io.ctx, r.blocks.as_ptr(), r.n) };
        }
        r.n = 0;
    }
}

pub unsafe fn sift_f2d_l0_dir_release_try(
    io: *const c_void,
    anchor: u32,
    follow_draining: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let io_p = io.cast::<CL0PageIO>();
    let mut pages = W5RelPages {
        io: io_p,
        blocks: [0; 128],
        n: 0,
    };
    let visitor = CL0ScanVisitor {
        after_page: Some(w5_rel_page),
        ctx: ptr::addr_of_mut!(pages).cast(),
        ..CL0ScanVisitor::default()
    };
    let st = unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::storage::l0::ops::shard_dir::sift_r3_l0_scan(
                io_p,
                anchor,
                &visitor,
                follow_draining,
            )
        })
    };
    sift_pg_base::try_status!(st);
    if pages.n > 0 {
        let ior = unsafe { &*io_p };
        if let Some(rel_fn) = ior.release {
            unsafe { rel_fn(ior.ctx, pages.blocks.as_ptr(), pages.n) };
        }
    }
    SiftStatus::Ok
}

/* ---- Uniq bloom filter hooks ---- */

#[repr(C)]
struct CColInFull {
    kind: i32,
    _pad0: u32,
    i: *const i64,
    f: *const f64,
    s: *const *const c_char,
    slen: *const u32,
    isnull: *const bool,
    tag: *const u8,
    hint: u8,
    _pad1: u8,
    scale: i8,
    _pad2: u8,
    group1: u16,
    _pad3: u16,
    eoff: *const u32,
    xpay: *const *const c_char,
    xplen: *const u32,
    dcode: *const u32,
    pdict: *const crate::f2::storage::abi::base::CDictEnc,
    astext: bool,
    _tail: [u8; 15],
}

fn w5_extract_cell(
    col: &CColInFull,
    r: usize,
    allow_num_exc: bool,
    out: &mut CColValueFull,
    isnull_out: &mut bool,
) -> bool {
    *out = unsafe { zeroed() };
    let tag = if !col.tag.is_null() {
        unsafe { *col.tag.add(r) }
    } else {
        0
    };
    if tag != 0 {
        if allow_num_exc && !col.xpay.is_null() && !col.xplen.is_null() {
            let xplen = unsafe { *col.xplen.add(r) };
            if xplen > 0 {
                out.isnull = true;
                out.xp = unsafe { *col.xpay.add(r) };
                out.xplen = xplen;
                *isnull_out = false;
                return true;
            }
        }
        return false;
    }
    if col.kind == SIFT_CELL_INT as i32 {
        let nl = !col.isnull.is_null() && unsafe { *col.isnull.add(r) };
        *isnull_out = nl;
        if !nl {
            out.v_bits = unsafe { *col.i.add(r) } as u64;
        }
        return true;
    }
    if col.kind == SIFT_CELL_STR as i32 {
        if !col.dcode.is_null() && !col.pdict.is_null() {
            let code = unsafe { *col.dcode.add(r) };
            if code == 0 {
                *isnull_out = true;
                return true;
            }
            let pd = unsafe { &*col.pdict };
            if code > pd.n {
                return false;
            }
            *isnull_out = false;
            let idx = (code - 1) as usize;
            out.v_bits = unsafe { (*pd.p.add(idx)) as usize as u64 };
            out.len = unsafe { *pd.len.add(idx) };
            return true;
        }
        if !col.isnull.is_null() && unsafe { *col.isnull.add(r) } {
            *isnull_out = true;
            return true;
        }
        *isnull_out = false;
        out.v_bits = unsafe { (*col.s.add(r)) as usize as u64 };
        out.len = unsafe { *col.slen.add(r) };
        return true;
    }
    false
}

pub unsafe fn sift_f2d_uniq_filter_begin_try(
    rel: *mut HostRel,
    est_rows: u64,
    cx: *mut HostMemCtx,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *out_ptr = ptr::null_mut();
        if rel.is_null() || est_rows == 0 || est_rows > SIFT_UNIQ_FILTER_MAX_ROWS {
            return SiftStatus::Ok;
        }
        let mut ver = 0u16;
        let st = crate::guard::run_ffi(err, || {
            crate::f2::storage::part::base::format_exports::sift_r3_part_write_version(
                rel, 0, &mut ver,
            )
        });
        if st != SiftStatus::Ok || ver < SIFT_PARTHDR_VERSION_2_3 {
            return st;
        }
        let mut info: CUniqFilterPgInfo = zeroed();
        let mut ok = false;
        let st = sift_f2d_uniq_filter_pg_init_try(rel, cx, (&raw mut info).cast(), &mut ok, err);
        if st != SiftStatus::Ok || !ok {
            return st;
        }
        let nblocks = uniq_bloom_nblocks(est_rows as u32, SIFT_UNIQ_BLOOM_BPK);
        let max_keys = SIFT_UNIQ_FILTER_MAX_ROWS
            .min((nblocks as u64) * SIFT_UNIQ_BLOOM_BLOCK_BITS / (SIFT_UNIQ_BLOOM_BPK as u64) + 64)
            as u32;
        let total_bytes = core::mem::size_of::<CUniqFilterHdr>()
            + (nblocks as usize) * (SIFT_UNIQ_BLOOM_BLOCK_BYTES as usize);
        let buf = pg_alloc(cx, total_bytes, true);
        if buf.is_null() {
            return SiftStatus::ErrOom;
        }
        let scratch = if info.need_scratch {
            let s = crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_create(
                cx,
                c"sift uniq filter scratch".as_ptr(),
                err,
            );
            if s.is_null() {
                return SiftStatus::ErrOom;
            }
            s
        } else {
            ptr::null_mut()
        };
        let words = buf
            .add(core::mem::size_of::<CUniqFilterHdr>())
            .cast::<u64>();
        let boxed = Box::into_raw(Box::new(UniqFilterBuild {
            info,
            scratch,
            aborted: false,
            nblocks,
            nkeys: 0,
            max_keys,
            buf,
            words,
        }));
        *out_ptr = boxed.cast();
        SiftStatus::Ok
    }
}

pub unsafe fn sift_f2d_uniq_filter_add_cols_try(
    b: *mut c_void,
    cols: *const c_void,
    ncols: c_int,
    nrows: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let br = &mut *b.cast::<UniqFilterBuild>();
        if br.aborted {
            return SiftStatus::Ok;
        }
        if cols.is_null() {
            br.aborted = true;
            return SiftStatus::Ok;
        }
        let cols_p = cols.cast::<CColInFull>();
        for r in 0..nrows as usize {
            let mut fp64 = SIFT_FIB64;
            let mut has_null = false;
            let mut ok = true;
            for k in 0..br.info.nkey_cols as usize {
                let c = br.info.leaf[k];
                let lanes = br.info.lanes[k];
                let mut v = [zeroed::<CColValueFull>(); 2];
                let mut nl = false;
                let mut h64 = 0u64;
                if c + lanes > ncols
                    || !w5_extract_cell(
                        &*cols_p.add(c as usize),
                        r,
                        br.info.is_numeric[k],
                        &mut v[0],
                        &mut nl,
                    )
                {
                    ok = false;
                    break;
                }
                if !nl && lanes == 2 {
                    let mut l1n = false;
                    if !w5_extract_cell(
                        &*cols_p.add((c + 1) as usize),
                        r,
                        false,
                        &mut v[1],
                        &mut l1n,
                    ) || (l1n && !v[0].isnull)
                    {
                        ok = false;
                        break;
                    }
                }
                if nl {
                    has_null = true;
                } else {
                    let st = sift_f2d_uniq_filter_pg_hash_try(
                        br.info.pg_ctx,
                        k as c_int,
                        v.as_ptr().cast(),
                        br.scratch,
                        &mut h64,
                        err,
                    );
                    sift_pg_base::try_status!(st);
                }
                let mix = h64
                    .wrapping_add(SIFT_FIB64)
                    .wrapping_add(fp64 << 6)
                    .wrapping_add(fp64 >> 2);
                fp64 = sift_fmix64(fp64 ^ mix);
            }
            if !ok {
                br.aborted = true;
                break;
            }
            if !(has_null && !br.info.nulls_not_distinct) {
                if br.nkeys >= br.max_keys {
                    br.aborted = true;
                    break;
                }
                uniq_bloom_put(br.words, br.nblocks, uniq_bloom_tag(fp64));
                br.nkeys += 1;
            }
            if !br.scratch.is_null() && ((r + 1) % 256) == 0 {
                crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_reset(br.scratch);
            }
        }
        if !br.scratch.is_null() {
            crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_reset(br.scratch);
        }
        SiftStatus::Ok
    }
}

pub unsafe fn sift_f2d_uniq_filter_finish(b: *mut c_void, len_out: *mut u64) -> *mut c_void {
    // SAFETY: caller guarantees `len_out` is writable when non-null.
    unsafe { sift_pg_base::guard::write_opt(len_out, 0) };
    if b.is_null() {
        return ptr::null_mut();
    }
    let br = unsafe { Box::from_raw(b.cast::<UniqFilterBuild>()) };
    if !br.scratch.is_null() {
        unsafe { crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_delete(br.scratch) };
    }
    if br.aborted {
        return ptr::null_mut();
    }
    let hdr = CUniqFilterHdr {
        magic: SIFT_UNIQ_FILTER_MAGIC,
        version: SIFT_UNIQ_FILTER_VERSION,
        nprobes: SIFT_UNIQ_BLOOM_PROBES as u8,
        flags: 0,
        nblocks: br.nblocks,
        nkeys: br.nkeys,
    };
    unsafe { ptr::write_unaligned(br.buf.cast::<CUniqFilterHdr>(), hdr) };
    if !len_out.is_null() {
        unsafe {
            *len_out = (core::mem::size_of::<CUniqFilterHdr>() as u64)
                + (br.nblocks as u64) * SIFT_UNIQ_BLOOM_BLOCK_BYTES;
        }
    }
    br.buf.cast()
}
