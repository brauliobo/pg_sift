use crate::guard::opt_slice;
use crate::guard::opt_slice_mut;
use crate::hooks::{sift_conn_keys_free, sift_conn_why_name};
use crate::hooks::{sift_explain_begin, sift_explain_end, sift_explain_int};
use crate::plan::abi::join::SIFT_STAR_MAX_DIMS;
use crate::plan::abi::star::{SAGG_J_ANTI_EQUI, maxalign};
use crate::plan::bridge::support::host_alloc_in;
use crate::plan::consts::OID_BOOL;
use crate::plan::host::join as join_host;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::{
    CSiftAggFoundFact, CSiftAggFoundStats, CSiftLookupReads, bms_add, bms_members, list_len,
    list_nth, pg_call, pg_call_ret,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::sync::atomic::{AtomicU64, Ordering};
use core::{ptr, slice};
use sift_abi::HostMemCtx;
use sift_abi::ffi::CSiftConnStamp;
use sift_col_api::agg_join::host_ops::{
    accum_lookup_reads, found_collect_probes, found_filter_present, found_pay_cols_match,
    found_serves,
};
use sift_host::SiftError;
use sift_maint::explain::{EXPLAIN_XI_KEEP, EXPLAIN_XI_OPT};
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_base::abi::engine::CExplainLine;
use sift_pg_base::zero::FromZeros;
use sift_planner::runtime_layout::found_shape_eligible;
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
pub unsafe fn sift_agg_lookup_mark(dim: &CSiftStarDim, dim_row: &[u32]) {
    unsafe {
        for &dr in dim_row {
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
pub unsafe fn sift_agg_lookup_unmatched(
    d: &CSiftStarDim,
    next: &mut u32,
    dim_row: *mut u32,
    cap: u32,
) -> u32 {
    unsafe {
        let (dim, cur) = (d, &mut *next);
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
pub unsafe fn sift_agg_found_flat_bytes(f: *const CSiftAggFound) -> u64 {
    let found = unsafe { &*f };
    maxalign(size_of::<CFoundFlat>() as u64)
        + (u64::from(found.changed.n) + u64::from(found.present.n)) * size_of::<i64>() as u64
}
pub unsafe fn sift_agg_found_flat_write(f: *const CSiftAggFound, dst: *mut c_char) {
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
pub unsafe extern "C" fn sift_agg_found_flat_map(
    src: *const c_char,
    cx: *mut HostMemCtx,
) -> *mut CSiftAggFound {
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
    let s = unsafe { slice::from_raw_parts(k.keys, k.n as usize) };
    s.binary_search(&key).is_ok()
}
pub unsafe fn sift_agg_found_apply(
    f: *const CSiftAggFound,
    flag: &CSiftVec,
    key: &CSiftVec,
    sel: &mut CSiftBatchSel,
) {
    unsafe {
        let (found, fv, kv) = (&*f, flag, key);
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
fn columns_of(quals: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let vars = join_host::complex::varattnos(quals)?;
    let mut cols = 0u64;
    for a in bms_members(vars)? {
        cols = bms_add(cols, a as i32 + FIRST_LOW_INVALID_ATTNO - 1)?;
    }
    Ok(cols)
}
fn prepare_resid_qual(estate: u64, quals: *mut sift_abi::PgNode) -> Result<ResidQual, SiftError> {
    Ok(ResidQual {
        qual: (join_host::prepare_qual(quals, estate as usize as *mut sift_abi::PgNode)?) as usize
            as u64,
        used: columns_of(quals)?,
    })
}
pub fn sift_agg_resid_new(cx: *mut sift_abi::PgNode, x: *const CSiftAggExt) -> *mut CSiftAggResid {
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
            let r_ptr = join_host::context_zero(cx, size_of::<CSiftAggResid>() as u64)?;
            let r = &mut *r_ptr.cast::<CSiftAggResid>();
            r.ncols = ext.nrcol;
            r.col = ext.rcol.as_ptr();
            let old = join_host::switch_context(cx)?[0];
            r.estate = u64_p(join_host::create_estate()?);
            let qcx =
                join_host::structs::tail::executor(r.estate as usize as *mut sift_abi::PgNode, 0)?
                    [0] as usize as *mut sift_abi::PgNode;
            join_host::switch_context(qcx)?[0];
            r.quals[0] = u64_p(ext.resid);
            for d in 0..ndims {
                r.quals[1 + d] = u64_p(ext.on[d]);
            }
            for i in 0..=ndims {
                if r.quals[i] != 0 {
                    r.all[i] =
                        prepare_resid_qual(r.estate, r.quals[i] as usize as *mut sift_abi::PgNode)?;
                }
            }
            r.econtext = u64_p(join_host::expr_context(
                r.estate as usize as *mut sift_abi::PgNode,
            )?);
            let desc = join_host::template_desc(r.ncols as u64)?;
            for i in 0..r.ncols.max(0) as usize {
                let typid = (*r.col.add(i)).typid;
                join_host::init_attribute(desc, (i + 1) as u64, u64::from(typid))?;
            }
            join_host::tupdesc_finalize(desc)?;
            r.slot = u64_p(join_host::single_slot(desc, 0)?);
            let sl =
                join_host::complex::tail::slot_values(r.slot as usize as *mut sift_abi::PgNode, 0)?;
            if r.ncols > 0 && !sl.1.is_null() {
                ptr::write_bytes(sl.1.cast::<bool>(), 1, r.ncols as usize);
            }
            join_host::set_exprcontext_ecxt_scantuple(
                r.econtext,
                r.slot as usize as *mut sift_abi::PgNode,
            )?;
            join_host::switch_context(old)?[0];
            Ok(r as *mut CSiftAggResid)
        })
    }
}
pub fn sift_agg_resid_free(r: *mut CSiftAggResid) {
    pg_call(|| {
        if r.is_null() {
            return Ok(());
        }
        let res = unsafe { &*r };
        join_host::drop_slot(res.slot as usize as *mut sift_abi::PgNode)?;
        join_host::free_estate(res.estate as usize as *mut sift_abi::PgNode)?;
        Ok(())
    });
}
fn run_resid_filter(
    r: &CSiftAggResid,
    q: ResidQual,
    cols: *const *const CSiftVec,
    bs: &mut CSiftBatchSel,
) -> Result<(), SiftError> {
    unsafe {
        let used_cols = bms_members(q.used as usize as *mut sift_abi::PgNode)?;
        let nwords = usize::from(bs.n_raw).div_ceil(64);
        let per_tuple = join_host::exprcontext_ecxt_per_tuple_memory(r.econtext)?;
        let sl =
            join_host::complex::tail::slot_values(r.slot as usize as *mut sift_abi::PgNode, 0)?;
        let vals = sl.0.cast::<usize>();
        let nulls = sl.1.cast::<bool>();
        for w in 0..nwords {
            let mut bits = bs.mask[w];
            while bits != 0 {
                let tz = bits.trailing_zeros();
                let row = (w as u32) * 64 + tz;
                bits &= bits - 1;
                join_host::reset_expr_context(r.econtext)?;
                let old = join_host::switch_context(per_tuple)?[0];
                join_host::clear_slot(r.slot as usize as *mut sift_abi::PgNode)?;
                for &ci in &used_cols {
                    let idx = ci as usize;
                    let (vptr, typid, scale) = {
                        let c = &*r.col.add(idx);
                        (*cols.add(idx), c.typid, c.scale)
                    };
                    let d = join_host::complex::tail::vec_datum_res(
                        vptr.cast_mut().cast(),
                        u64::from(row),
                        u64::from(typid),
                        i64::from(scale) as u64,
                    )?;
                    *vals.add(idx) = d.0 as usize;
                    *nulls.add(idx) = d.1 != 0;
                }
                join_host::store_virtual(r.slot as usize as *mut sift_abi::PgNode)?[0];
                let keep =
                    join_host::eval_qual(q.qual as usize as *mut sift_abi::PgNode, r.econtext)?
                        != 0;
                join_host::switch_context(old)?[0];
                if !keep {
                    bs.mask[w] &= !(1u64 << (row & 63));
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn resid_has(r: *const CSiftAggResid, dim: c_int) -> bool {
    if r.is_null() {
        return false;
    }
    let idx = (1 + dim) as usize;
    let res = unsafe { &*r };
    idx < res.all.len() && res.all[idx].qual != 0
}
pub unsafe fn sift_agg_resid_filter(
    r: *mut CSiftAggResid,
    dim: c_int,
    cols: *const *const CSiftVec,
    bs: *mut CSiftBatchSel,
) {
    pg_call(|| {
        let (res, sel) = unsafe { (&*r, &mut *bs) };
        run_resid_filter(res, res.all[(1 + dim) as usize], cols, sel)
    });
}
pub unsafe fn sift_agg_resid_filter_head(
    r: *mut CSiftAggResid,
    dim: c_int,
    n: c_int,
    cols: *const *const CSiftVec,
    bs: *mut CSiftBatchSel,
) {
    unsafe {
        pg_call(|| {
            if n == 0 {
                return Ok(());
            }
            let res = &mut *r;
            let idx = (1 + dim) as usize;
            let qcx = join_host::structs::tail::executor(
                res.estate as usize as *mut sift_abi::PgNode,
                0,
            )?[0] as usize as *mut sift_abi::PgNode;
            if res.head[idx].is_null() {
                let len = list_len(res.quals[idx] as usize as *mut sift_abi::PgList)?;
                res.head[idx] =
                    join_host::context_zero(qcx, (len * size_of::<ResidQual>()) as u64)?.cast();
            }
            let slot_q = &mut *res.head[idx].add((n - 1) as usize);
            if slot_q.qual == 0 {
                let old = join_host::switch_context(qcx)?[0];
                let head_l = join_host::copy_head(
                    res.quals[idx] as usize as *mut sift_abi::PgNode,
                    n as i64,
                )?;
                *slot_q = prepare_resid_qual(res.estate, head_l)?;
                join_host::switch_context(old)?[0];
            }
            let q = *slot_q;
            run_resid_filter(res, q, cols, &mut *bs)
        });
    }
}
pub fn cb_lookup_reads_walk(
    ctx: *mut sift_abi::PgNode,
    ps: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let ps0 = join_host::structs::tail::plan_state(ps)?;
    let ps1 = join_host::structs::tail::state_exprs(ps, 0)?;
    if !ps1[3].is_null() {
        let ptag = (join_host::structs::tail::plan(ps0[1] as usize as *mut sift_abi::PgNode)?[0]
            & 0xffff) as u32;
        let is_scan = matches!(ptag, 1..=4);
        let is_ix = matches!(ptag, 2 | 3 | 5);
        let ins = join_host::complex::tail::planner_cost_units(ps1[3])?;
        let r = unsafe { &mut *ctx.cast::<CSiftLookupReads>() };
        accum_lookup_reads(sift_col_api::agg_join::host_ops::AccumLookupReadsArgs {
            is_table_or_index_scan: is_scan,
            is_index_scan: is_ix,
            ntuples: f64::from_bits(ins.0),
            nfiltered1: f64::from_bits(ins.1),
            nfiltered2: f64::from_bits(ins.2),
            nloops: f64::from_bits(ins.3),
            read: &mut r.read,
            loaded: &mut r.loaded,
            index_scans: &mut r.index_scans,
        });
    }
    join_host::exec_state_callback(ps, ctx).map(|v| v[0])
}
pub extern "C" fn sift_lookup_reads(ps: *mut c_void, r: *mut CSiftLookupReads) -> bool {
    pg_call_ret(false, || {
        Ok(cb_lookup_reads_walk(r.cast::<c_void>().cast(), ps.cast())? != 0)
    })
}
pub fn explain_lookup_reads(
    dims: *mut sift_abi::PgNode,
    es: *mut sift_abi::PgExplainState,
) -> Result<(), SiftError> {
    unsafe {
        if join_host::explainstate_analyze(es.cast())? == 0 {
            return Ok(());
        }
        let mut r = CSiftLookupReads::default();
        let nd = list_len(dims.cast())?;
        for i in 0..nd {
            let ps = list_nth(dims.cast(), i)?.cast::<c_void>();
            cb_lookup_reads_walk((&raw mut r).cast::<c_void>().cast(), ps.cast())?;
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
        let mut ln: CExplainLine = FromZeros::new_zeroed();
        sift_explain_begin(&raw mut ln, es, c"Lookup".as_ptr());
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
        Ok(())
    }
}
fn found_shape(x: &CSiftAggExt, d: usize) -> bool {
    let xd = &x.dim[d];
    found_shape_eligible(sift_planner::runtime_layout::FoundShapeEligibleArgs {
        mode: xd.mode,
        nkeys: xd.nkeys,
        null_safe: xd.null_safe,
        fsrc0: xd.fsrc[0],
        kx0: xd.kx[0],
        kres0: xd.kres[0],
        kvarno0: xd.kvarno[0],
        has_on_quals: !x.on[d].is_null(),
        ftype0: xd.ftype[0],
        ktype0: xd.ktype[0],
    })
}
pub extern "C" fn sift_agg_found_serves(
    spec: *const CSiftAggSpec,
    fact: *const CSiftAggFoundFact,
) -> bool {
    unsafe {
        pg_call_ret(false, || {
            let (sp, f) = (&*spec, &*fact);
            let has_conn = if f.ops.is_null() {
                false
            } else {
                join_host::complex::tail::storeops_conn(f.ops.cast_mut().cast())? != 0
            };
            let (unnest, has_resid) = {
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
        let ext = unsafe { &*x };
        let di = d as usize;
        if join_host::complex::tail::storeops_conn(ops.cast_mut().cast())? == 0
            || !found_shape(ext, di)
        {
            return Ok(false);
        }
        let xd = &ext.dim[di];
        let parent = join_host::complex::tail::path_info(child.cast_mut().cast())?[2] as usize
            as *mut sift_abi::PgNode;
        let r0 = join_host::structs::relation(parent)?;
        let npay = (xd.npay.max(0) as usize).min(xd.pcol.len());
        if (r0[0] & 0xff) != 0
            || ((r0[0] >> 8) & 0xff) != 0
            || r0[2] != 0
            || !found_pay_cols_match(&xd.pcol[..npay], xd.kcol[0])
        {
            return Ok(false);
        }
        let index = join_host::open_index(u64::from(fact_index))?;
        let heap_oid = join_host::structs::tail::relation_info(index)?[2];
        let heap = join_host::open_table(heap_oid)?;
        let child_relid = r0[0] >> 32;
        let parent_oid = join_host::complex::tail::planner_rte_info(root.cast(), child_relid)?.1;
        let conn = join_host::complex::tail::dimension_cache_open(
            ops.cast_mut().cast(),
            heap,
            index,
            i64::from(xd.fatt[0]) as u64,
            parent_oid,
            i64::from(xd.kcol[0]) as u64,
        )?
        .0 as i64 as i32;
        join_host::close_table(heap, 0)?;
        join_host::close_index(index, 0)?;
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
    unsafe {
        pg_call_ret(ptr::null_mut(), || {
            let (f_in, ext, st) = (&*fact, &*x, &mut *stats);
            let di = d as usize;
            if !found_shape(ext, di) {
                return Ok(ptr::null_mut());
            }
            let xd = &ext.dim[di];
            let wt = join_host::complex::tail::dimcache_whole_table(
                ps.cast(),
                i64::from(xd.kcol[0]) as u64,
            )?;
            let parent = wt.0 as usize as *mut sift_abi::PgNode;
            let key = wt.1 as i64 as i16;
            if parent.is_null() {
                return Ok(ptr::null_mut());
            }
            for c in 0..xd.npay.max(0) as usize {
                let pw = join_host::complex::tail::dimcache_whole_table(
                    ps.cast(),
                    i64::from(xd.pcol[c]) as u64,
                )?;
                if pw.0 == 0 || (pw.1 as i64 as i16) != key || xd.ptype[c] != xd.ktype[0] {
                    return Ok(ptr::null_mut());
                }
            }
            let parent_oid = join_host::structs::tail::relation_info(parent)?[0];
            let cr = join_host::complex::tail::dimension_cache_open(
                f_in.ops.cast_mut().cast(),
                f_in.heap.cast(),
                f_in.index.cast(),
                i64::from(xd.fatt[0]) as u64,
                parent_oid,
                i64::from(key) as u64,
            )?;
            let conn = cr.0 as i64 as i32;
            if conn < 0 {
                return Ok(ptr::null_mut());
            }
            let pidx_oid = cr.1;
            let f_ptr = join_host::context_zero(cx.cast(), size_of::<CSiftAggFound>() as u64)?;
            let found = &mut *f_ptr.cast::<CSiftAggFound>();
            found.conn = conn;
            found.mode = xd.mode;
            let pidx = join_host::open_index(pidx_oid)?;
            let mut stamp: CSiftConnStamp = CSiftConnStamp::default();
            let pr = join_host::complex::tail::dimension_cache_find(
                f_in.ops.cast_mut().cast(),
                f_in.index.cast(),
                conn as u64,
                (&raw mut stamp).cast(),
            )?;
            let mut why: *const c_char = pr.0.cast();
            let clean = !pr.1.is_null();
            if why.is_null() {
                let v = join_host::ext::tail::jrnl_vouches(
                    parent,
                    pidx,
                    (&raw const stamp).cast_mut().cast(),
                    f_in.snap.cast(),
                )? as u32;
                if v != 0 {
                    why = sift_conn_why_name(v as i32);
                }
            }
            if why.is_null()
                && !clean
                && join_host::ext::tail::jrnl_inserted_rows(
                    parent,
                    pidx,
                    (&raw const stamp).cast_mut().cast(),
                    f_in.snap.cast(),
                )? > 0
            {
                why = c"parent rows inserted since the stamp".as_ptr();
            }
            if why.is_null() {
                let v = join_host::ext::tail::jrnl_changed(
                    parent,
                    pidx,
                    (&raw const stamp).cast_mut().cast(),
                    f_in.snap.cast(),
                    (&raw mut found.changed).cast(),
                )? as u32;
                if v != 0 {
                    why = sift_conn_why_name(v as i32);
                }
            }
            let ch_n = found.changed.n as usize;
            if why.is_null() {
                let (ks, kps) = (
                    opt_slice(found.changed.keys, ch_n),
                    opt_slice(found.changed.kept, ch_n),
                );
                if found_collect_probes(ks, kps, &mut []).is_none() {
                    why = c"too many keys deleted or changed".as_ptr();
                }
            }
            join_host::close_index(pidx, 0)?;
            if !why.is_null() {
                if st.why.is_null() {
                    st.why = why;
                }
                sift_conn_keys_free((&raw mut found.changed).cast());
                join_host::free(f_ptr)?;
                return Ok(ptr::null_mut());
            }
            let alloc_n = ch_n.max(1);
            let probe = join_host::context_zero(cx.cast(), (alloc_n * size_of::<i64>()) as u64)?;
            let one = join_host::context_zero(cx.cast(), (alloc_n * size_of::<bool>()) as u64)?;
            found.present.keys =
                join_host::context_zero(cx.cast(), (alloc_n * size_of::<i64>()) as u64)?.cast();
            let np = {
                let (ks, kps, po) = (
                    opt_slice(found.changed.keys, ch_n),
                    opt_slice(found.changed.kept, ch_n),
                    opt_slice_mut(probe.cast::<i64>(), alloc_n),
                );
                found_collect_probes(ks, kps, po).unwrap_or(0)
            };
            if np > 0 {
                join_host::ext::tail::conn_probe_begin(
                    cx.cast(),
                    parent,
                    i64::from(key) as u64,
                    f_in.snap.cast(),
                    probe,
                    u64::from(np),
                    one,
                )?;
            }
            found.present.n = {
                let (ks, kps, pok, pout) = (
                    opt_slice(found.changed.keys, ch_n),
                    opt_slice(found.changed.kept, ch_n),
                    opt_slice(one.cast::<bool>(), np as usize),
                    opt_slice_mut(found.present.keys, alloc_n),
                );
                found_filter_present(ks, kps, pok, pout)
            };
            st.probes += u64::from(np);
            st.proofs += 1;
            st.keys += u64::from(found.changed.n);
            Ok(found as *mut CSiftAggFound)
        })
    }
}
pub extern "C" fn sift_agg_found_col(f: *const CSiftAggFound) -> CSiftAggCol {
    let conn = unsafe { (*f).conn };
    CSiftAggCol {
        attno: -2 - conn,
        typid: OID_BOOL,
        src: 0,
        ..FromZeros::new_zeroed()
    }
}
pub extern "C" fn sift_agg_found_explain(
    s: *const CSiftAggFoundStats,
    es: *mut sift_abi::PgExplainState,
) {
    pg_call(|| {
        let st = unsafe { &*s };
        let e = es.cast::<c_void>();
        if st.proofs > 0 {
            join_host::explain_count(
                e.cast(),
                c"Lookup Existence Proofs",
                i64::from(st.proofs) as u64,
            )?;
            join_host::explain(
                e.cast(),
                c"Lookup Keys Requiring Verification"
                    .as_ptr()
                    .cast_mut()
                    .cast(),
                2,
                &[0, st.keys],
            )?[0];
            join_host::explain_count(e.cast(), c"Parent Heap Fetches", st.probes)?;
        }
        if !st.why.is_null() {
            join_host::explain(
                e.cast(),
                c"Lookup Proof Fallback".as_ptr().cast_mut().cast(),
                0,
                &[u64_p(st.why.cast_mut().cast::<c_void>())],
            )?[0];
        }
        Ok(())
    });
}

sift_pg_base::from_zeros!(CSiftConnKeys);
