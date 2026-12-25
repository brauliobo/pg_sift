//! Live Rust implementation of `agg/join/lookup.c`, `agg/join/found.c`, and
//! residual/lookup/found portions of `agg_plan_join_host.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::HostMemCtx;
use sift_abi::ffi::CSiftConnStamp;
use sift_col_api::agg_join::host_ops::{
    accum_lookup_reads, found_collect_probes, found_filter_present, found_pay_cols_match,
    found_serves,
};
use sift_host::SiftError;
use sift_maint::explain::{EXPLAIN_XI_KEEP, EXPLAIN_XI_OPT};
use sift_planner::r3_runtime::found_shape_eligible;

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};
use crate::agg2_planner_ffi::host_alloc_in;
use crate::agg2_planner_ffi::star_abi::{CSiftStarDim, SAGG_J_ANTI_EQUI, maxalign};
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggSpec};
use crate::r3_ajsp_ffi::join_pg_leaf::{
    CSiftAggFoundFact, CSiftAggFoundStats, CSiftLookupReads, OID_BOOL, bms_add, bms_members, jpg,
    jpg_in, jpg4, list_len, list_nth, p_u64, pc_u64, pg_call, pg_call_ret, u64_p, u64_pm,
};
use crate::r3_apc_ffi::join_abi::SIFT_STAR_MAX_DIMS;
use crate::r3_core_ffi::explain_json::{
    CExplainLine, sift_explain_begin, sift_explain_end, sift_explain_int,
};
use crate::r3_f1_bm_ffi::conn::{sift_conn_keys_free, sift_conn_why_name};

const FOUND_MAX_KEYS: u64 = 16384;
const FIRST_LOW_INVALID_ATTNO: i32 = -7;

/// C-ABI mirror of `SiftConnKeys` (`src/col/api/journal.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftConnKeys {
    pub keys: *mut i64,
    pub kept: *mut bool,
    pub added: *mut bool,
    pub n: u32,
    pub cap: u32,
    pub nkept: u64,
}

/// C-ABI mirror of `SiftAggFound` (`src/agg/join/found.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFound {
    pub conn: c_int,
    pub mode: u32,
    pub changed: CSiftConnKeys,
    pub present: CSiftConnKeys,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CFoundFlat {
    conn: c_int,
    mode: u32,
    nchanged: u32,
    npresent: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct ResidQual {
    qual: u64,
    used: u64,
}

/// Rust-owned `SiftAggResid` (`src/agg/join/lookup.h`, opaque to C callers).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggResid {
    ncols: c_int,
    col: *const CSiftAggCol,
    estate: u64,
    econtext: u64,
    quals: [u64; 1 + SIFT_STAR_MAX_DIMS],
    all: [ResidQual; 1 + SIFT_STAR_MAX_DIMS],
    head: [*mut ResidQual; 1 + SIFT_STAR_MAX_DIMS],
    slot: u64,
}

/// Marks matched dimension rows in `d->matched` (`pub(crate)` — called directly by `pipe_ffi`).
///
/// # Safety
/// `d` and `dim_row[0..n]` must be valid; `d.matched` must cover all non-zero row indices.
pub(crate) unsafe fn sift_agg_lookup_mark(d: *const CSiftStarDim, dim_row: *const u32, n: u32) {
    // SAFETY: caller guarantees `d` is valid.
    let dim = unsafe { &*d };
    for i in 0..n as usize {
        // SAFETY: `i < n`.
        let dr = unsafe { *dim_row.add(i) };
        if dr == 0 {
            continue;
        }
        let row = (dr - 1) as usize;
        let word_idx = row >> 6;
        let bit = 1u64 << (row & 63);
        // SAFETY: `row < dim.nrows` and `dim.matched` has enough words.
        let word_ptr = unsafe { dim.matched.add(word_idx) };
        if !dim.shared_matches {
            // SAFETY: unshared match bitset is exclusively mutated by this backend.
            unsafe { *word_ptr |= bit };
        } else {
            // SAFETY: `word_ptr` is 8-byte aligned in shared DSM memory.
            let atomic = unsafe { &*word_ptr.cast::<AtomicU64>() };
            if (atomic.load(Ordering::Relaxed) & bit) == 0 {
                atomic.fetch_or(bit, Ordering::Relaxed);
            }
        }
    }
}

/// Collects up to `cap` unmatched 1-based dimension row indices (`pub(crate)` — called by `pipe_ffi`).
///
/// # Safety
/// `d`, `next`, and `dim_row[0..cap]` must be valid.
pub(crate) unsafe fn sift_agg_lookup_unmatched(
    d: *const CSiftStarDim,
    next: *mut u32,
    dim_row: *mut u32,
    cap: u32,
) -> u32 {
    // SAFETY: caller guarantees valid pointers.
    let dim = unsafe { &*d };
    // SAFETY: `next` is valid and uniquely accessed.
    let cur = unsafe { &mut *next };
    let mut n = 0u32;
    while *cur < dim.nrows && n < cap {
        let idx = *cur as usize;
        // SAFETY: `idx < dim.nrows`.
        let word = unsafe { *dim.matched.add(idx >> 6) };
        if ((word >> (idx & 63)) & 1) == 0 {
            // SAFETY: `n < cap`.
            unsafe { *dim_row.add(n as usize) = *cur + 1 };
            n += 1;
        }
        *cur += 1;
    }
    n
}

/// Serialized byte size for `SiftAggFound` (`sift_agg_found_flat_bytes`).
///
/// # Safety
/// `f` must be a valid `SiftAggFound*`.
pub unsafe extern "C" fn sift_agg_found_flat_bytes(f: *const CSiftAggFound) -> u64 {
    // SAFETY: `f` is valid.
    let found = unsafe { &*f };
    maxalign(size_of::<CFoundFlat>() as u64)
        + (u64::from(found.changed.n) + u64::from(found.present.n)) * size_of::<i64>() as u64
}

/// Serializes `SiftAggFound` into `dst` (`sift_agg_found_flat_write`).
///
/// # Safety
/// `f` must be valid and `dst` must have at least `sift_agg_found_flat_bytes(f)` writable bytes.
pub unsafe extern "C" fn sift_agg_found_flat_write(f: *const CSiftAggFound, dst: *mut c_char) {
    // SAFETY: `f` and `dst` are valid.
    unsafe {
        let found = &*f;
        let hdr = CFoundFlat {
            conn: found.conn,
            mode: found.mode,
            nchanged: found.changed.n,
            npresent: found.present.n,
        };
        ptr::write(dst.cast::<CFoundFlat>(), hdr);
        let keys = dst
            .add(maxalign(size_of::<CFoundFlat>() as u64) as usize)
            .cast::<i64>();
        if found.changed.n > 0 {
            ptr::copy_nonoverlapping(found.changed.keys, keys, found.changed.n as usize);
        }
        if found.present.n > 0 {
            ptr::copy_nonoverlapping(
                found.present.keys,
                keys.add(found.changed.n as usize),
                found.present.n as usize,
            );
        }
    }
}

/// Maps a serialized `SiftAggFound` block in place (`sift_agg_found_flat_map`).
///
/// # Safety
/// `src` must point to a block written by `sift_agg_found_flat_write`; `cx` must be a valid `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_found_flat_map(
    src: *const c_char,
    cx: *mut HostMemCtx,
) -> *mut CSiftAggFound {
    // SAFETY: `src` and `cx` are valid.
    unsafe {
        let h = ptr::read(src.cast::<CFoundFlat>());
        let keys = src
            .add(maxalign(size_of::<CFoundFlat>() as u64) as usize)
            .cast::<i64>()
            .cast_mut();
        let f = host_alloc_in(cx, size_of::<CSiftAggFound>(), true).cast::<CSiftAggFound>();
        (*f).conn = h.conn;
        (*f).mode = h.mode;
        (*f).changed.keys = keys;
        (*f).changed.n = h.nchanged;
        (*f).present.keys = keys.add(h.nchanged as usize);
        (*f).present.n = h.npresent;
        f
    }
}

#[inline]
unsafe fn conn_keys_has(k: &CSiftConnKeys, key: i64) -> bool {
    if k.n == 0 || k.keys.is_null() {
        return false;
    }
    // SAFETY: `k.keys` is a sorted slice of `k.n` elements.
    let s = unsafe { slice::from_raw_parts(k.keys, k.n as usize) };
    s.binary_search(&key).is_ok()
}

/// Filters `bs` using connected-index found flags and journal changed/present sets.
///
/// # Safety
/// `f`, `flag`, `key`, and `bs` must be valid; `flag` and `key` must be dense `SVEC_I64` vectors.
pub unsafe extern "C" fn sift_agg_found_apply(
    f: *const CSiftAggFound,
    flag: *const CSiftVec,
    key: *const CSiftVec,
    bs: *mut CSiftBatchSel,
) {
    // SAFETY: caller guarantees all pointers are valid.
    unsafe {
        let found = &*f;
        let fv = &*flag;
        let kv = &*key;
        let sel = &mut *bs;
        let anti = found.mode == SAGG_J_ANTI_EQUI;
        let fdata = fv.data.cast::<i64>();
        let kdata = kv.data.cast::<i64>();
        let nraw = sel.n_raw as usize;

        for r in 0..nraw {
            let word = r >> 6;
            let bit = 1u64 << (r & 63);
            if (sel.mask[word] & bit) == 0 {
                continue;
            }
            let k = *kdata.add(r);
            let matched = kv.valid_at(r)
                && ((fv.valid_at(r) && *fdata.add(r) != 0 && !conn_keys_has(&found.changed, k))
                    || conn_keys_has(&found.present, k));
            if matched == anti {
                sel.mask[word] &= !bit;
            }
        }
    }
}

// ---- Residual qual filter (formerly agg_plan_join_host.c) ----

fn columns_of(quals: u64) -> Result<u64, SiftError> {
    let vars = jpg(501, quals, 1, 0)?;
    let mut cols = 0u64;
    for a in bms_members(vars)? {
        cols = bms_add(cols, a as i32 + FIRST_LOW_INVALID_ATTNO - 1)?;
    }
    Ok(cols)
}

fn prepare_resid_qual(estate: u64, quals: u64) -> Result<ResidQual, SiftError> {
    Ok(ResidQual {
        qual: jpg(100, quals, estate, 4)?,
        used: columns_of(quals)?,
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_resid_new(cx: *mut c_void, x: *const CSiftAggExt) -> *mut CSiftAggResid {
    pg_call_ret(ptr::null_mut(), || {
        if x.is_null() {
            return Ok(ptr::null_mut());
        }
        // SAFETY: `x` is a valid `CSiftAggExt*`.
        let ext = unsafe { &*x };
        let ndims = ext.ndims.max(0) as usize;
        let mut any = !ext.resid.is_null();
        for d in 0..ndims {
            any |= !ext.on[d].is_null();
        }
        if !any {
            return Ok(ptr::null_mut());
        }
        let r_ptr = jpg(103, u64_pm(cx), size_of::<CSiftAggResid>() as u64, 5)?;
        // SAFETY: `r_ptr` is newly zero-allocated `CSiftAggResid`.
        let r = unsafe { &mut *p_u64::<CSiftAggResid>(r_ptr) };
        r.ncols = ext.nrcol;
        r.col = ext.rcol.as_ptr();
        let old = jpg(103, u64_pm(cx), 0, 2)?;
        r.estate = jpg(101, 0, 0, 0)?;
        let qcx = jpg4(86, r.estate, 0, 0, &[])?[0];
        jpg(103, qcx, 0, 2)?;
        r.quals[0] = u64_pm(ext.resid);
        for d in 0..ndims {
            r.quals[1 + d] = u64_pm(ext.on[d]);
        }
        for i in 0..=ndims {
            if r.quals[i] != 0 {
                r.all[i] = prepare_resid_qual(r.estate, r.quals[i])?;
            }
        }
        r.econtext = jpg(101, r.estate, 0, 1)?;
        let desc = jpg(102, r.ncols as u64, 0, 3)?;
        for i in 0..r.ncols.max(0) as usize {
            // SAFETY: `i < r.ncols`.
            let typid = unsafe { (*r.col.add(i)).typid };
            jpg_in(107, desc, (i + 1) as u64, 4, &[u64::from(typid)])?;
        }
        jpg(107, desc, 0, 5)?;
        r.slot = jpg(102, desc, 0, 0)?;
        let sl = jpg4(506, r.slot, 0, 3, &[])?;
        if r.ncols > 0 && sl[1] != 0 {
            // SAFETY: `tts_isnull` holds `r.ncols` booleans.
            unsafe { ptr::write_bytes(p_u64::<bool>(sl[1]), 1, r.ncols as usize) };
        }
        jpg(106, r.econtext, r.slot, 3)?;
        jpg(103, old, 0, 2)?;
        Ok(r as *mut CSiftAggResid)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_resid_free(r: *mut CSiftAggResid) {
    pg_call(|| {
        if r.is_null() {
            return Ok(());
        }
        // SAFETY: `r` is a valid `CSiftAggResid*`.
        let res = unsafe { &*r };
        jpg(107, res.slot, 0, 0)?;
        jpg(106, res.estate, 0, 1)?;
        Ok(())
    });
}

fn run_resid_filter(
    r: &CSiftAggResid,
    q: ResidQual,
    cols: *const *const CSiftVec,
    bs: &mut CSiftBatchSel,
) -> Result<(), SiftError> {
    let used_cols = bms_members(q.used)?;
    let nwords = usize::from(bs.n_raw).div_ceil(64);
    let per_tuple = jpg(101, r.econtext, 0, 2)?;
    let sl = jpg4(506, r.slot, 0, 3, &[])?;
    let vals = p_u64::<usize>(sl[0]);
    let nulls = p_u64::<bool>(sl[1]);
    for w in 0..nwords {
        let mut bits = bs.mask[w];
        while bits != 0 {
            let tz = bits.trailing_zeros();
            let row = (w as u32) * 64 + tz;
            bits &= bits - 1;
            jpg(106, r.econtext, 0, 2)?;
            let old = jpg(103, per_tuple, 0, 2)?;
            jpg(107, r.slot, 0, 1)?;
            for &ci in &used_cols {
                let idx = ci as usize;
                // SAFETY: `idx` is a valid column index from `q.used`.
                let (vptr, typid, scale) = unsafe {
                    let c = &*r.col.add(idx);
                    (*cols.add(idx), c.typid, c.scale)
                };
                let d = jpg4(
                    507,
                    u64_p(vptr),
                    u64::from(row),
                    5,
                    &[u64::from(typid), i64::from(scale) as u64],
                )?;
                // SAFETY: `idx < r.ncols`.
                unsafe {
                    *vals.add(idx) = d[0] as usize;
                    *nulls.add(idx) = d[1] != 0;
                }
            }
            jpg(102, r.slot, 0, 1)?;
            let keep = jpg(100, q.qual, r.econtext, 5)? != 0;
            jpg(103, old, 0, 2)?;
            if !keep {
                bs.mask[w] &= !(1u64 << (row & 63));
            }
        }
    }
    Ok(())
}

/// Returns whether residual slot `dim` (`-1` = final resid, `>= 0` = dim ON) has a compiled qual.
///
/// # Safety
/// `r` must be null or a valid `CSiftAggResid*`.
pub(crate) unsafe fn resid_has(r: *const CSiftAggResid, dim: c_int) -> bool {
    if r.is_null() {
        return false;
    }
    let idx = (1 + dim) as usize;
    // SAFETY: `r` is non-null and valid.
    let res = unsafe { &*r };
    idx < res.all.len() && res.all[idx].qual != 0
}

/// # Safety
/// `r`, `cols`, and `bs` must be valid for the active batch.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_resid_filter(
    r: *mut CSiftAggResid,
    dim: c_int,
    cols: *const *const CSiftVec,
    bs: *mut CSiftBatchSel,
) {
    pg_call(|| {
        // SAFETY: caller guarantees valid pointers.
        let res = unsafe { &*r };
        // SAFETY: caller guarantees valid mutable `bs`.
        let sel = unsafe { &mut *bs };
        run_resid_filter(res, res.all[(1 + dim) as usize], cols, sel)
    });
}

/// # Safety
/// `r`, `cols`, and `bs` must be valid for the active batch.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_resid_filter_head(
    r: *mut CSiftAggResid,
    dim: c_int,
    n: c_int,
    cols: *const *const CSiftVec,
    bs: *mut CSiftBatchSel,
) {
    pg_call(|| {
        if n == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees valid pointers.
        let res = unsafe { &mut *r };
        let idx = (1 + dim) as usize;
        let qcx = jpg4(86, res.estate, 0, 0, &[])?[0];
        if res.head[idx].is_null() {
            let len = list_len(res.quals[idx])?;
            res.head[idx] = p_u64(jpg(103, qcx, (len * size_of::<ResidQual>()) as u64, 5)?);
        }
        // SAFETY: `n >= 1` and `res.head[idx]` covers `list_len(res.quals[idx])` entries.
        let slot_q = unsafe { &mut *res.head[idx].add((n - 1) as usize) };
        if slot_q.qual == 0 {
            let old = jpg(103, qcx, 0, 2)?;
            let head_l = jpg(3, res.quals[idx], n as u64, 4)?;
            *slot_q = prepare_resid_qual(res.estate, head_l)?;
            jpg(103, old, 0, 2)?;
        }
        let q = *slot_q;
        // SAFETY: caller guarantees valid mutable `bs`.
        run_resid_filter(res, q, cols, unsafe { &mut *bs })
    });
}

// ---- Lookup read instrumentation walk & EXPLAIN ----

pub(crate) fn cb_lookup_reads_walk(ctx: *mut c_void, ps: u64) -> Result<u64, SiftError> {
    let ps0 = jpg4(82, ps, 0, 0, &[])?;
    let ps1 = jpg4(83, ps, 0, 0, &[])?;
    if ps1[3] != 0 {
        let ptag = (jpg4(78, ps0[1], 0, 0, &[])?[0] & 0xffff) as u32;
        let is_scan = matches!(ptag, 1..=4);
        let is_ix = matches!(ptag, 2 | 3 | 5);
        let ins = jpg4(506, ps1[3], 0, 7, &[])?;
        // SAFETY: `ctx` is a valid `*mut CSiftLookupReads`.
        let r = unsafe { &mut *ctx.cast::<CSiftLookupReads>() };
        accum_lookup_reads(
            is_scan,
            is_ix,
            f64::from_bits(ins[0]),
            f64::from_bits(ins[1]),
            f64::from_bits(ins[2]),
            f64::from_bits(ins[3]),
            &mut r.read,
            &mut r.loaded,
            &mut r.index_scans,
        );
    }
    jpg(101, ps, ctx as usize as u64, 4)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_lookup_reads(ps: *mut c_void, r: *mut CSiftLookupReads) -> bool {
    pg_call_ret(false, || {
        Ok(cb_lookup_reads_walk(r.cast::<c_void>(), u64_pm(ps))? != 0)
    })
}

pub(crate) fn explain_lookup_reads(dims: u64, es: u64) -> Result<(), SiftError> {
    if jpg(104, es, 0, 3)? == 0 {
        return Ok(());
    }
    let mut r = CSiftLookupReads::default();
    let nd = list_len(dims)?;
    for i in 0..nd {
        let ps = list_nth(dims, i)?;
        cb_lookup_reads_walk((&raw mut r).cast::<c_void>(), ps)?;
    }
    let items = [
        (
            c"Lookup Rows Read",
            c"rows read",
            r.read as i64,
            EXPLAIN_XI_KEEP,
        ),
        (
            c"Lookup Rows Loaded",
            c"rows loaded",
            r.loaded as i64,
            EXPLAIN_XI_KEEP,
        ),
        (
            c"Lookup Index Scans",
            c"index scans",
            r.index_scans as i64,
            EXPLAIN_XI_OPT,
        ),
    ];
    // SAFETY: `CExplainLine` is initialized by `sift_explain_begin` before use.
    let mut ln: CExplainLine = unsafe { core::mem::zeroed() };
    // SAFETY: all strings are static NUL-terminated literals; `es` is a valid `ExplainState*`.
    unsafe {
        sift_explain_begin(&raw mut ln, p_u64(es), c"Lookup".as_ptr());
        for (prop, short, val, flags) in items {
            sift_explain_int(
                &raw mut ln,
                prop.as_ptr(),
                ptr::null(),
                short.as_ptr(),
                val,
                flags,
            );
        }
        sift_explain_end(&raw mut ln);
    }
    Ok(())
}

// ---- Connected-index found proof host adapter ----

fn found_shape(x: &CSiftAggExt, d: usize) -> bool {
    let xd = &x.dim[d];
    found_shape_eligible(
        xd.mode,
        xd.nkeys,
        xd.null_safe,
        xd.fsrc[0],
        xd.kx[0],
        xd.kres[0],
        xd.kvarno[0],
        !x.on[d].is_null(),
        xd.ftype[0],
        xd.ktype[0],
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_found_serves(
    spec: *const CSiftAggSpec,
    fact: *const CSiftAggFoundFact,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: caller passes valid `spec` and `fact`.
        let (sp, f) = unsafe { (&*spec, &*fact) };
        let has_conn = if f.ops.is_null() {
            false
        } else {
            // Check ops->conn != NULL via a lightweight check: ops is `SiftStoreOps*`
            // Wait: `found_planned` / `found_serves` only check `fact->ops->conn != NULL`!
            // Let's check: can we check `f.ops` directly? No, SiftStoreOps layout isn't mirrored.
            // Wait: `sift_store_ops_for_oid`? No, we have `ops` pointer directly!
            // Let's inspect `SiftStoreOps`: wait, `agg_plan_pg_join.c` case 507 c==8 checks ops,
            // let's make sure we have a leaf check for `ops->conn != NULL`!
            jpg4(507, u64_p(f.ops), 10, 8, &[])?[0] != 0
        };
        // SAFETY: `sp.ext` is valid when `sift_agg_found_serves` is called.
        let (unnest, has_resid) = unsafe {
            let x = &*sp.ext;
            (x.unnest, !x.resid.is_null())
        };
        Ok(found_serves(
            !f.index.is_null(),
            has_conn,
            sp.rows,
            unnest,
            has_resid,
        ))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_found_planned(
    root: *mut c_void,
    ops: *const c_void,
    fact_index: u32,
    x: *const CSiftAggExt,
    d: c_int,
    child: *const c_void,
) -> bool {
    pg_call_ret(false, || {
        if ops.is_null() || x.is_null() {
            return Ok(false);
        }
        // SAFETY: `x` is valid.
        let ext = unsafe { &*x };
        let di = d as usize;
        if jpg4(507, u64_p(ops), 10, 8, &[])?[0] == 0 || !found_shape(ext, di) {
            return Ok(false);
        }
        let xd = &ext.dim[di];
        let parent = jpg4(504, u64_p(child), 0, 3, &[])?[2];
        let r0 = jpg4(58, parent, 0, 0, &[])?;
        let npay = (xd.npay.max(0) as usize).min(xd.pcol.len());
        if (r0[0] & 0xff) != 0
            || ((r0[0] >> 8) & 0xff) != 0
            || r0[2] != 0
            || !found_pay_cols_match(&xd.pcol[..npay], xd.kcol[0])
        {
            return Ok(false);
        }
        let index = jpg(104, u64::from(fact_index), 1, 0)?;
        let heap_oid = jpg4(87, index, 0, 0, &[])?[2];
        let heap = jpg(104, heap_oid, 0, 0)?;
        let child_relid = r0[0] >> 32;
        let parent_oid = jpg4(504, u64_pm(root), child_relid, 0, &[0])?[1];
        let conn = jpg4(
            507,
            u64_p(ops),
            0,
            8,
            &[
                heap,
                index,
                i64::from(xd.fatt[0]) as u64,
                parent_oid,
                i64::from(xd.kcol[0]) as u64,
            ],
        )?[0] as i64 as i32;
        jpg(108, heap, 0, 0)?;
        jpg(108, index, 0, 1)?;
        Ok(conn >= 0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_found_open(
    fact: *const CSiftAggFoundFact,
    x: *const CSiftAggExt,
    d: c_int,
    ps: *mut c_void,
    cx: *mut c_void,
    stats: *mut CSiftAggFoundStats,
) -> *mut CSiftAggFound {
    pg_call_ret(ptr::null_mut(), || {
        // SAFETY: caller passes valid `fact`, `x`, `stats`.
        let (f_in, ext, st) = unsafe { (&*fact, &*x, &mut *stats) };
        let di = d as usize;
        if !found_shape(ext, di) {
            return Ok(ptr::null_mut());
        }
        let xd = &ext.dim[di];
        let wt = jpg4(507, u64_pm(ps), i64::from(xd.kcol[0]) as u64, 9, &[])?;
        let parent = wt[0];
        let key = wt[1] as i64 as i16;
        if parent == 0 {
            return Ok(ptr::null_mut());
        }
        for c in 0..xd.npay.max(0) as usize {
            let pw = jpg4(507, u64_pm(ps), i64::from(xd.pcol[c]) as u64, 9, &[])?;
            if pw[0] == 0 || (pw[1] as i64 as i16) != key || xd.ptype[c] != xd.ktype[0] {
                return Ok(ptr::null_mut());
            }
        }
        let parent_oid = jpg4(87, parent, 0, 0, &[])?[0];
        let cr = jpg4(
            507,
            u64_p(f_in.ops),
            0,
            8,
            &[
                u64_pm(f_in.heap),
                u64_pm(f_in.index),
                i64::from(xd.fatt[0]) as u64,
                parent_oid,
                i64::from(key) as u64,
            ],
        )?;
        let conn = cr[0] as i64 as i32;
        if conn < 0 {
            return Ok(ptr::null_mut());
        }
        let pidx_oid = cr[1];
        let f_ptr = jpg(103, u64_pm(cx), size_of::<CSiftAggFound>() as u64, 5)?;
        // SAFETY: `f_ptr` is newly zero-allocated `CSiftAggFound`.
        let found = unsafe { &mut *p_u64::<CSiftAggFound>(f_ptr) };
        found.conn = conn;
        found.mode = xd.mode;
        let pidx = jpg(104, pidx_oid, 1, 0)?;
        // SAFETY: zero-initialized `CSiftConnStamp` is valid.
        let mut stamp: CSiftConnStamp = unsafe { core::mem::zeroed() };
        let pr = jpg4(
            507,
            u64_p(f_in.ops),
            1,
            8,
            &[u64_pm(f_in.index), conn as u64, u64_pm(&mut stamp)],
        )?;
        let mut why: *const c_char = pc_u64(pr[0]);
        let clean = pr[1] != 0;
        if why.is_null() {
            let v = jpg_in(144, parent, pidx, 1, &[u64_p(&stamp), u64_pm(f_in.snap)])? as u32;
            if v != 0 {
                why = sift_conn_why_name(v as c_int);
            }
        }
        if why.is_null()
            && !clean
            && jpg_in(144, parent, pidx, 2, &[u64_p(&stamp), u64_pm(f_in.snap)])? > 0
        {
            why = c"parent rows inserted since the stamp".as_ptr();
        }
        if why.is_null() {
            let v = jpg_in(
                144,
                parent,
                pidx,
                3,
                &[
                    u64_p(&stamp),
                    u64_pm(f_in.snap),
                    FOUND_MAX_KEYS,
                    u64_pm(&mut found.changed),
                ],
            )? as u32;
            if v != 0 {
                why = sift_conn_why_name(v as c_int);
            }
        }
        let ch_n = found.changed.n as usize;
        if why.is_null() {
            // SAFETY: `changed.keys` and `changed.kept` cover `ch_n` elements.
            let (ks, kps) = unsafe {
                (
                    crate::guard::opt_slice(found.changed.keys, ch_n),
                    crate::guard::opt_slice(found.changed.kept, ch_n),
                )
            };
            if found_collect_probes(ks, kps, &mut []).is_none() {
                why = c"too many keys deleted or changed".as_ptr();
            }
        }
        jpg(108, pidx, 0, 1)?;
        if !why.is_null() {
            if st.why.is_null() {
                st.why = why;
            }
            // SAFETY: `found.changed` was populated by `sift_jrnl_changed`.
            unsafe {
                sift_conn_keys_free((&raw mut found.changed).cast());
            }
            jpg(107, f_ptr, 0, 6)?;
            return Ok(ptr::null_mut());
        }
        let alloc_n = ch_n.max(1);
        let probe = jpg(103, u64_pm(cx), (alloc_n * size_of::<i64>()) as u64, 5)?;
        let one = jpg(103, u64_pm(cx), (alloc_n * size_of::<bool>()) as u64, 5)?;
        found.present.keys = p_u64(jpg(
            103,
            u64_pm(cx),
            (alloc_n * size_of::<i64>()) as u64,
            5,
        )?);
        let np = {
            // SAFETY: all slices match `ch_n` / `alloc_n`.
            let (ks, kps, po) = unsafe {
                (
                    crate::guard::opt_slice(found.changed.keys, ch_n),
                    crate::guard::opt_slice(found.changed.kept, ch_n),
                    crate::guard::opt_slice_mut(p_u64::<i64>(probe), alloc_n),
                )
            };
            found_collect_probes(ks, kps, po).unwrap_or(0)
        };
        if np > 0 {
            jpg_in(
                151,
                u64_pm(cx),
                parent,
                6,
                &[
                    i64::from(key) as u64,
                    u64_pm(f_in.snap),
                    probe,
                    u64::from(np),
                    one,
                ],
            )?;
        }
        found.present.n = {
            // SAFETY: slices match `ch_n` / `np` / `alloc_n`.
            let (ks, kps, pok, pout) = unsafe {
                (
                    crate::guard::opt_slice(found.changed.keys, ch_n),
                    crate::guard::opt_slice(found.changed.kept, ch_n),
                    crate::guard::opt_slice(pc_u64::<bool>(one), np as usize),
                    crate::guard::opt_slice_mut(found.present.keys, alloc_n),
                )
            };
            found_filter_present(ks, kps, pok, pout)
        };
        st.probes += u64::from(np);
        st.proofs += 1;
        st.keys += u64::from(found.changed.n);
        Ok(found as *mut CSiftAggFound)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_found_col(f: *const CSiftAggFound) -> CSiftAggCol {
    // SAFETY: caller guarantees `f` is valid.
    let conn = unsafe { (*f).conn };
    CSiftAggCol {
        attno: -2 - conn,
        typid: OID_BOOL,
        src: 0,
        ..unsafe { core::mem::zeroed() }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_found_explain(s: *const CSiftAggFoundStats, es: *mut c_void) {
    pg_call(|| {
        // SAFETY: caller passes valid `s`.
        let st = unsafe { &*s };
        let e = u64_pm(es);
        if st.proofs > 0 {
            jpg_in(
                109,
                e,
                u64_p(c"Lookup Existence Proofs".as_ptr()),
                2,
                &[0, i64::from(st.proofs) as u64],
            )?;
            jpg_in(
                109,
                e,
                u64_p(c"Lookup Keys Requiring Verification".as_ptr()),
                2,
                &[0, st.keys],
            )?;
            jpg_in(
                109,
                e,
                u64_p(c"Parent Heap Fetches".as_ptr()),
                2,
                &[0, st.probes],
            )?;
        }
        if !st.why.is_null() {
            jpg_in(
                109,
                e,
                u64_p(c"Lookup Proof Fallback".as_ptr()),
                0,
                &[u64_p(st.why)],
            )?;
        }
        Ok(())
    });
}
