//! Live Rust implementation of `agg/join/lookup.c`, `agg/join/found.c`, and
//! residual/lookup/found portions of `agg_plan_join_host.c`.

use crate::plan::host::join as join_host;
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
use sift_planner::runtime_layout::found_shape_eligible;

use crate::hooks::{sift_conn_keys_free, sift_conn_why_name};
use crate::hooks::{sift_explain_begin, sift_explain_end, sift_explain_int};
use crate::plan::abi::join::SIFT_STAR_MAX_DIMS;
use crate::plan::abi::star::{SAGG_J_ANTI_EQUI, maxalign};
use crate::plan::bridge::support::host_alloc_in;
use crate::plan::consts::OID_BOOL;
use crate::plan::join::pg::CSiftAggFoundFact;
use crate::plan::join::pg::CSiftAggFoundStats;
use crate::plan::join::pg::CSiftLookupReads;
use crate::plan::join::pg::bms_add;
use crate::plan::join::pg::bms_members;
use crate::plan::join::pg::list_len;
use crate::plan::join::pg::list_nth;
use crate::plan::join::pg::p_u64;
use crate::plan::join::pg::pc_u64;
use crate::plan::join::pg::pg_call;
use crate::plan::join::pg::pg_call_ret;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::u64_pm;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_base::abi::engine::CExplainLine;

const FOUND_MAX_KEYS: u64 = 16384;
const FIRST_LOW_INVALID_ATTNO: i32 = -7;

/// C-ABI mirror of `SiftConnKeys` (`src/col/pg.h`).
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

/// C-ABI mirror of `SiftAggFound` (`src/agg/expr/pg.h`).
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

/// Rust-owned `SiftAggResid` (`src/agg/expr/pg.h`, opaque to C callers).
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

/// Marks matched dimension rows in `d->matched` (`pub` — called directly by `node::pipe`).
///
/// # Safety
/// `d` and `dim_row[0..n]` must be valid; `d.matched` must cover all non-zero row indices.
pub unsafe fn sift_agg_lookup_mark(d: *const CSiftStarDim, dim_row: *const u32, n: u32) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let dim = &*d;
        for &dr in sift_pg_base::guard::opt_slice(dim_row, n as usize) {
            if dr == 0 {
                continue;
            }
            let row = (dr - 1) as usize;
            let word_idx = row >> 6;
            let bit = 1u64 << (row & 63);
            let word_ptr = dim.matched.add(word_idx);
            if !dim.shared_matches {
                *word_ptr |= bit;
            } else {
                let atomic = &*word_ptr.cast::<AtomicU64>();
                if (atomic.load(Ordering::Relaxed) & bit) == 0 {
                    atomic.fetch_or(bit, Ordering::Relaxed);
                }
            }
        }
    }
}

/// Collects up to `cap` unmatched 1-based dimension row indices (`pub` — called by `node::pipe`).
///
/// # Safety
/// `d`, `next`, and `dim_row[0..cap]` must be valid.
pub unsafe fn sift_agg_lookup_unmatched(
    d: *const CSiftStarDim,
    next: *mut u32,
    dim_row: *mut u32,
    cap: u32,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (dim, cur) = (&*d, &mut *next);
        let mut n = 0u32;
        while *cur < dim.nrows && n < cap {
            let idx = *cur as usize;
            let word = *dim.matched.add(idx >> 6);
            if ((word >> (idx & 63)) & 1) == 0 {
                *dim_row.add(n as usize) = *cur + 1;
                n += 1;
            }
            *cur += 1;
        }
        n
    }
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
fn conn_keys_has(k: &CSiftConnKeys, key: i64) -> bool {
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
    let vars = join_host::complex::ast(quals, 1, 0, &[])?[0];
    let mut cols = 0u64;
    for a in bms_members(vars)? {
        cols = bms_add(cols, a as i32 + FIRST_LOW_INVALID_ATTNO - 1)?;
    }
    Ok(cols)
}

fn prepare_resid_qual(estate: u64, quals: u64) -> Result<ResidQual, SiftError> {
    Ok(ResidQual {
        qual: join_host::execute_node(quals, estate, 4, &[])?[0],
        used: columns_of(quals)?,
    })
}

pub extern "C" fn sift_agg_resid_new(cx: *mut c_void, x: *const CSiftAggExt) -> *mut CSiftAggResid {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        pg_call_ret(ptr::null_mut(), || {
            if x.is_null() {
                return Ok(ptr::null_mut());
            }
            let ext = &*x;
            let ndims = ext.ndims.max(0) as usize;
            let mut any = !ext.resid.is_null();
            for d in 0..ndims {
                any |= !ext.on[d].is_null();
            }
            if !any {
                return Ok(ptr::null_mut());
            }
            let r_ptr =
                join_host::memory(u64_pm(cx), size_of::<CSiftAggResid>() as u64, 5, &[])?[0];
            let r = &mut *p_u64::<CSiftAggResid>(r_ptr);
            r.ncols = ext.nrcol;
            r.col = ext.rcol.as_ptr();
            let old = join_host::memory(u64_pm(cx), 0, 2, &[])?[0];
            r.estate = join_host::executor_state(0, 0, 0)?[0];
            let qcx = join_host::structs::tail::executor(r.estate, 0)?[0];
            join_host::memory(qcx, 0, 2, &[])?[0];
            r.quals[0] = u64_pm(ext.resid);
            for d in 0..ndims {
                r.quals[1 + d] = u64_pm(ext.on[d]);
            }
            for i in 0..=ndims {
                if r.quals[i] != 0 {
                    r.all[i] = prepare_resid_qual(r.estate, r.quals[i])?;
                }
            }
            r.econtext = join_host::executor_state(r.estate, 0, 1)?[0];
            let desc = join_host::slot(r.ncols as u64, 0, 3)?[0];
            for i in 0..r.ncols.max(0) as usize {
                let typid = (*r.col.add(i)).typid;
                join_host::finish_slot(desc, (i + 1) as u64, 4, &[u64::from(typid)])?[0];
            }
            join_host::finish_slot(desc, 0, 5, &[])?[0];
            r.slot = join_host::slot(desc, 0, 0)?[0];
            let sl = join_host::complex::tail::execute(r.slot, 0, 3, &[])?;
            if r.ncols > 0 && sl[1] != 0 {
                ptr::write_bytes(p_u64::<bool>(sl[1]), 1, r.ncols as usize);
            }
            join_host::finish_node(r.econtext, r.slot, 3, &[])?[0];
            join_host::memory(old, 0, 2, &[])?[0];
            Ok(r as *mut CSiftAggResid)
        })
    }
}

pub extern "C" fn sift_agg_resid_free(r: *mut CSiftAggResid) {
    pg_call(|| {
        if r.is_null() {
            return Ok(());
        }
        // SAFETY: `r` is a valid `CSiftAggResid*`.
        let res = unsafe { &*r };
        join_host::finish_slot(res.slot, 0, 0, &[])?[0];
        join_host::finish_node(res.estate, 0, 1, &[])?[0];
        Ok(())
    });
}

fn run_resid_filter(
    r: &CSiftAggResid,
    q: ResidQual,
    cols: *const *const CSiftVec,
    bs: &mut CSiftBatchSel,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let used_cols = bms_members(q.used)?;
        let nwords = usize::from(bs.n_raw).div_ceil(64);
        let per_tuple = join_host::executor_state(r.econtext, 0, 2)?[0];
        let sl = join_host::complex::tail::execute(r.slot, 0, 3, &[])?;
        let vals = p_u64::<usize>(sl[0]);
        let nulls = p_u64::<bool>(sl[1]);
        for w in 0..nwords {
            let mut bits = bs.mask[w];
            while bits != 0 {
                let tz = bits.trailing_zeros();
                let row = (w as u32) * 64 + tz;
                bits &= bits - 1;
                join_host::finish_node(r.econtext, 0, 2, &[])?[0];
                let old = join_host::memory(per_tuple, 0, 2, &[])?[0];
                join_host::finish_slot(r.slot, 0, 1, &[])?[0];
                for &ci in &used_cols {
                    let idx = ci as usize;
                    let (vptr, typid, scale) = {
                        let c = &*r.col.add(idx);
                        (*cols.add(idx), c.typid, c.scale)
                    };
                    let d = join_host::complex::tail::lookup(
                        u64_p(vptr),
                        u64::from(row),
                        5,
                        &[u64::from(typid), i64::from(scale) as u64],
                    )?;

                    *vals.add(idx) = d[0] as usize;
                    *nulls.add(idx) = d[1] != 0;
                }
                join_host::slot(r.slot, 0, 1)?[0];
                let keep = join_host::execute_node(q.qual, r.econtext, 5, &[])?[0] != 0;
                join_host::memory(old, 0, 2, &[])?[0];
                if !keep {
                    bs.mask[w] &= !(1u64 << (row & 63));
                }
            }
        }
        Ok(())
    }
}

/// Returns whether residual slot `dim` (`-1` = final resid, `>= 0` = dim ON) has a compiled qual.
///
/// # Safety
/// `r` must be null or a valid `CSiftAggResid*`.
pub unsafe fn resid_has(r: *const CSiftAggResid, dim: c_int) -> bool {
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
pub unsafe extern "C" fn sift_agg_resid_filter(
    r: *mut CSiftAggResid,
    dim: c_int,
    cols: *const *const CSiftVec,
    bs: *mut CSiftBatchSel,
) {
    pg_call(|| {
        // SAFETY: caller guarantees valid pointers.
        // SAFETY: caller guarantees valid mutable `bs`.
        let (res, sel) = unsafe { (&*r, &mut *bs) };
        run_resid_filter(res, res.all[(1 + dim) as usize], cols, sel)
    });
}

/// # Safety
/// `r`, `cols`, and `bs` must be valid for the active batch.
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
        let qcx = join_host::structs::tail::executor(res.estate, 0)?[0];
        if res.head[idx].is_null() {
            let len = list_len(res.quals[idx])?;
            res.head[idx] =
                p_u64(join_host::memory(qcx, (len * size_of::<ResidQual>()) as u64, 5, &[])?[0]);
        }
        // SAFETY: `n >= 1` and `res.head[idx]` covers `list_len(res.quals[idx])` entries.
        let slot_q = unsafe { &mut *res.head[idx].add((n - 1) as usize) };
        if slot_q.qual == 0 {
            let old = join_host::memory(qcx, 0, 2, &[])?[0];
            let head_l = join_host::combine_lists(res.quals[idx], n as u64, 4)?[0];
            *slot_q = prepare_resid_qual(res.estate, head_l)?;
            join_host::memory(old, 0, 2, &[])?[0];
        }
        let q = *slot_q;
        // SAFETY: caller guarantees valid mutable `bs`.
        run_resid_filter(res, q, cols, unsafe { &mut *bs })
    });
}

// ---- Lookup read instrumentation walk & EXPLAIN ----

pub fn cb_lookup_reads_walk(ctx: *mut c_void, ps: u64) -> Result<u64, SiftError> {
    let ps0 = join_host::structs::tail::plan_state(ps)?;
    let ps1 = join_host::structs::tail::state_exprs(ps, 0)?;
    if ps1[3] != 0 {
        let ptag = (join_host::structs::tail::plan(ps0[1])?[0] & 0xffff) as u32;
        let is_scan = matches!(ptag, 1..=4);
        let is_ix = matches!(ptag, 2 | 3 | 5);
        let ins = join_host::complex::tail::execute(ps1[3], 0, 7, &[])?;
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
    join_host::executor_state(ps, ctx as usize as u64, 4).map(|v| v[0])
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_lookup_reads(ps: *mut c_void, r: *mut CSiftLookupReads) -> bool {
    pg_call_ret(false, || {
        Ok(cb_lookup_reads_walk(r.cast::<c_void>(), u64_pm(ps))? != 0)
    })
}

pub fn explain_lookup_reads(dims: u64, es: u64) -> Result<(), SiftError> {
    if join_host::open_relation(es, 0, 3)?[0] == 0 {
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
            join_host::complex::tail::lookup(u64_p(f.ops), 10, 8, &[])?[0] != 0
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

pub extern "C" fn sift_agg_found_planned(
    root: *mut sift_abi::HostPlannerInfo,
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
        if join_host::complex::tail::lookup(u64_p(ops), 10, 8, &[])?[0] == 0
            || !found_shape(ext, di)
        {
            return Ok(false);
        }
        let xd = &ext.dim[di];
        let parent = join_host::complex::tail::range_table(u64_p(child), 0, 3, &[])?[2];
        let r0 = join_host::structs::relation(parent)?;
        let npay = (xd.npay.max(0) as usize).min(xd.pcol.len());
        if (r0[0] & 0xff) != 0
            || ((r0[0] >> 8) & 0xff) != 0
            || r0[2] != 0
            || !found_pay_cols_match(&xd.pcol[..npay], xd.kcol[0])
        {
            return Ok(false);
        }
        let index = join_host::open_relation(u64::from(fact_index), 1, 0)?[0];
        let heap_oid = join_host::structs::tail::relation_info(index)?[2];
        let heap = join_host::open_relation(heap_oid, 0, 0)?[0];
        let child_relid = r0[0] >> 32;
        let parent_oid =
            join_host::complex::tail::range_table(u64_pm(root), child_relid, 0, &[0])?[1];
        let conn = join_host::complex::tail::lookup(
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
        join_host::close_relation(heap, 0, 0)?[0];
        join_host::close_relation(index, 0, 1)?[0];
        Ok(conn >= 0)
    })
}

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
        let wt =
            join_host::complex::tail::lookup(u64_pm(ps), i64::from(xd.kcol[0]) as u64, 9, &[])?;
        let parent = wt[0];
        let key = wt[1] as i64 as i16;
        if parent == 0 {
            return Ok(ptr::null_mut());
        }
        for c in 0..xd.npay.max(0) as usize {
            let pw =
                join_host::complex::tail::lookup(u64_pm(ps), i64::from(xd.pcol[c]) as u64, 9, &[])?;
            if pw[0] == 0 || (pw[1] as i64 as i16) != key || xd.ptype[c] != xd.ktype[0] {
                return Ok(ptr::null_mut());
            }
        }
        let parent_oid = join_host::structs::tail::relation_info(parent)?[0];
        let cr = join_host::complex::tail::lookup(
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
        let f_ptr = join_host::memory(u64_pm(cx), size_of::<CSiftAggFound>() as u64, 5, &[])?[0];
        // SAFETY: `f_ptr` is newly zero-allocated `CSiftAggFound`.
        let found = unsafe { &mut *p_u64::<CSiftAggFound>(f_ptr) };
        found.conn = conn;
        found.mode = xd.mode;
        let pidx = join_host::open_relation(pidx_oid, 1, 0)?[0];
        let mut stamp: CSiftConnStamp = CSiftConnStamp::default();
        let pr = join_host::complex::tail::lookup(
            u64_p(f_in.ops),
            1,
            8,
            &[u64_pm(f_in.index), conn as u64, u64_pm(&mut stamp)],
        )?;
        let mut why: *const c_char = pc_u64(pr[0]);
        let clean = pr[1] != 0;
        if why.is_null() {
            let v =
                join_host::ext::tail::route(parent, pidx, 1, &[u64_p(&stamp), u64_pm(f_in.snap)])?
                    [0] as u32;
            if v != 0 {
                why = sift_conn_why_name(v as c_int);
            }
        }
        if why.is_null()
            && !clean
            && join_host::ext::tail::route(parent, pidx, 2, &[u64_p(&stamp), u64_pm(f_in.snap)])?[0]
                > 0
        {
            why = c"parent rows inserted since the stamp".as_ptr();
        }
        if why.is_null() {
            let v = join_host::ext::tail::route(
                parent,
                pidx,
                3,
                &[
                    u64_p(&stamp),
                    u64_pm(f_in.snap),
                    FOUND_MAX_KEYS,
                    u64_pm(&mut found.changed),
                ],
            )?[0] as u32;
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
        join_host::close_relation(pidx, 0, 1)?[0];
        if !why.is_null() {
            if st.why.is_null() {
                st.why = why;
            }
            // SAFETY: `found.changed` was populated by `sift_jrnl_changed`.
            unsafe { sift_conn_keys_free((&raw mut found.changed).cast()) };
            join_host::finish_slot(f_ptr, 0, 6, &[])?[0];
            return Ok(ptr::null_mut());
        }
        let alloc_n = ch_n.max(1);
        let probe = join_host::memory(u64_pm(cx), (alloc_n * size_of::<i64>()) as u64, 5, &[])?[0];
        let one = join_host::memory(u64_pm(cx), (alloc_n * size_of::<bool>()) as u64, 5, &[])?[0];
        found.present.keys =
            p_u64(join_host::memory(u64_pm(cx), (alloc_n * size_of::<i64>()) as u64, 5, &[])?[0]);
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
            join_host::ext::tail::explain_join(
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
            )?[0];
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
pub extern "C" fn sift_agg_found_explain(
    s: *const CSiftAggFoundStats,
    es: *mut sift_abi::PgExplainState,
) {
    pg_call(|| {
        // SAFETY: caller passes valid `s`.
        let st = unsafe { &*s };
        let e = u64_pm(es);
        if st.proofs > 0 {
            join_host::explain(
                e,
                u64_p(c"Lookup Existence Proofs".as_ptr()),
                2,
                &[0, i64::from(st.proofs) as u64],
            )?[0];
            join_host::explain(
                e,
                u64_p(c"Lookup Keys Requiring Verification".as_ptr()),
                2,
                &[0, st.keys],
            )?[0];
            join_host::explain(
                e,
                u64_p(c"Parent Heap Fetches".as_ptr()),
                2,
                &[0, st.probes],
            )?[0];
        }
        if !st.why.is_null() {
            join_host::explain(
                e,
                u64_p(c"Lookup Proof Fallback".as_ptr()),
                0,
                &[u64_p(st.why)],
            )?[0];
        }
        Ok(())
    });
}
