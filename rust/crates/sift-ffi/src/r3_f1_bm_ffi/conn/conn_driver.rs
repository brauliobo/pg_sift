//! Rust orchestration for Format 1 connected indexes: declaration resolution,
//! auto-connect, fill/stale lifecycles, journal enablement, and fill SRF
//! (replaces non-leaf C orchestration in `src/host_pg/f1_pg_conn{,_ext}.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::col::{SIFT_COLD_FOUND, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_BOOL};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColDef;
use crate::ffi_guard;
use crate::flip1_bm25::SiftSegEntry;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{CpgCall, cpg_call};
use crate::r3_f1_bm_ffi::abi::SiftConnStampC;
use crate::r3_f1_bm_ffi::conn::decl::sift_conn_specs_free;
use crate::r3_f1_bm_ffi::conn::fill_found::{
    sift_conn_probe_cheaper, sift_fill_list_limit, sift_rs_conn_stale_one,
};
use crate::r3_f1_bm_ffi::conn::keys_probe::sift_rs_conn_keyset_load;
use crate::r3_f1_bm_ffi::conn::{
    SIFT_CONN_OK, SIFT_CONN_STAMP_CLEAN, SiftConnGenC, SiftConnSpecsC, sift_rs_conn_gen,
    sift_rs_conn_take,
};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl};

const SIFT_CONN_MAX_CONNECTIONS: usize = 8;
const SIFT_COL_MAX_COLS: c_int = 128;
const SIFT_SEG_UNIT: u16 = 0x8000;
const SQLSTATE_UNDEFINED_COLUMN: u32 = ((b'4' as u32 - 48) & 0x3F)
    | (((b'2' as u32 - 48) & 0x3F) << 6)
    | (((b'7' as u32 - 48) & 0x3F) << 12)
    | (((b'0' as u32 - 48) & 0x3F) << 18)
    | (((b'3' as u32 - 48) & 0x3F) << 24);

unsafe extern "C" {
    fn sift_cpg_conn_op(op: i32, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_conn_wbuf_rows(
        index: *mut c_void,
        e: *const SiftSegEntry,
        is_wbuf_out: *mut bool,
        rows_out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

fn cn_op(op: i32, c: &mut CpgCall) -> Result<(), SiftError> {
    cpg_call(sift_cpg_conn_op, op, c)
}

fn cstr(p: *const c_char) -> &'static str {
    if p.is_null() {
        ""
    } else {
        // SAFETY: caller provides a valid NUL-terminated string.
        unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
    }
}

fn conn_specs(index: *mut c_void) -> Result<*mut SiftConnSpecsC, SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = index;
    cn_op(0, &mut c)?;
    Ok(c.p[1].cast())
}

fn connect_each(
    heap: *mut c_void,
    index: *mut c_void,
    specs: *mut SiftConnSpecsC,
    start: bool,
) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = heap;
    c.p[1] = index;
    c.p[2] = specs.cast();
    c.b[0] = start;
    cn_op(1, &mut c)?;
    let n = c.i[0].max(0) as usize;
    let tables = unsafe { crate::guard::opt_slice(c.p[3].cast::<u32>(), n) }.to_vec();
    let indexes = unsafe { crate::guard::opt_slice(c.p[4].cast::<u32>(), n) }.to_vec();
    let mut seen: Vec<u32> = Vec::with_capacity(n);
    for i in 0..n {
        let mut step = CpgCall::default();
        step.p[0] = index;
        step.u[0] = u64::from(tables[i]);
        step.u[1] = u64::from(indexes[i]);
        step.b[0] = start;
        cn_op(2, &mut step)?;
        if !start {
            seen.push(indexes[i]);
        }
    }
    // SAFETY: `specs` was allocated by `conn_specs`.
    unsafe { sift_conn_specs_free(specs) };
    if !start {
        let mut dr = CpgCall::default();
        dr.p[0] = index;
        dr.p[1] = if seen.is_empty() {
            ptr::null_mut()
        } else {
            seen.as_mut_ptr().cast()
        };
        dr.i[0] = seen.len() as i64;
        cn_op(3, &mut dr)?;
    }
    Ok(())
}

/// Rust driver for `sift_conn_resolve`, `sift_conn_start`, and `sift_conn_alter`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_lifecycle(
    mode: c_int,
    heap: *mut c_void,
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut h = heap;
        if mode == 2 {
            let mut o = CpgCall::default();
            o.p[0] = index;
            cn_op(4, &mut o)?;
            h = o.p[1];
        }
        let step = (|| -> Result<(), SiftError> {
            if mode == 0 || mode == 2 {
                let s = conn_specs(index)?;
                if s.is_null() {
                    let mut dr = CpgCall::default();
                    dr.p[0] = index;
                    cn_op(3, &mut dr)?;
                } else {
                    connect_each(h, index, s, false)?;
                }
            }
            if mode == 1 || mode == 2 {
                let s = conn_specs(index)?;
                if !s.is_null() {
                    connect_each(h, index, s, true)?;
                }
            }
            Ok(())
        })();
        if mode == 2 {
            let mut cl = CpgCall::default();
            cl.p[0] = h;
            let cl_res = cn_op(5, &mut cl);
            step?;
            return cl_res;
        }
        step
    })
}

/// Rust driver for `sift_conn_leaves`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_leaves(
    index: *mut c_void,
    defs: *mut SiftColDef,
    mut n: c_int,
    max: c_int,
    found: *mut c_int,
    nconn: *mut c_int,
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        // SAFETY: `nconn` is writable.
        unsafe { *nconn = 0 };
        let specs = conn_specs(index)?;
        if specs.is_null() {
            unsafe { *out_n = n };
            return Ok(());
        }
        let sn = unsafe { (*specs).n };
        let lim = max.min(SIFT_COL_MAX_COLS);
        if n + sn > lim {
            return Err(SiftError::Limit {
                msg: format!("an index with connections holds at most {lim} columns"),
                detail: String::new(),
                hint: "Leave out the columns the queries do not read, or create several indexes."
                    .into(),
            });
        }
        let mut nc: c_int = 0;
        for ci in 0..(sn.max(0) as usize) {
            let sp = unsafe { &*(*specs).c[ci] };
            let mut q = CpgCall::default();
            q.p[0] = index;
            q.p[1] = sp.fk.cast();
            cn_op(6, &mut q)?;
            let fk = q.i[0] as i16;
            if fk == 0 {
                let fks = cstr(sp.fk);
                return Err(SiftError::HostSqlState {
                    sqlstate: SQLSTATE_UNDEFINED_COLUMN,
                    msg: format!("connect: \"{fks}\" is not a column of this index"),
                    detail: String::new(),
                    hint: "Name the column of the index that holds the key of the parent table."
                        .into(),
                });
            }
            // SAFETY: `found[ci]` and `defs[n]` are within bounds.
            unsafe {
                *found.add(ci) = n;
                *defs.add(n as usize) = SiftColDef {
                    id: n as i16,
                    parent: -1,
                    attno: fk,
                    col_type: SIFT_COLT_BOOL,
                    kind: SIFT_COLK_SCALAR,
                    store: SIFT_COLS_INT,
                    scale: 0,
                    lanes: 0,
                    lane: 0,
                    flags: SIFT_COLD_FOUND,
                    path: q.p[2].cast(),
                    name: ptr::null(),
                };
            }
            n += 1;
            nc += 1;
        }
        unsafe {
            sift_conn_specs_free(specs);
            *nconn = nc;
            *out_n = n;
        }
        Ok(())
    })
}

/// Rust driver for `sift_conn_find`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_find(
    heap: *mut c_void,
    index: *mut c_void,
    fk: i16,
    parent_relid: u32,
    parent_key: i16,
    found_out: *mut c_int,
    pidx_out: *mut u32,
    out_c: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        unsafe { *out_c = -1 };
        let specs = conn_specs(index)?;
        if specs.is_null() {
            return Ok(());
        }
        let sn = unsafe { (*specs).n.max(0) as usize };
        for ci in 0..sn {
            let sp = unsafe { (*specs).c[ci] };
            let mut q = CpgCall::default();
            q.p[0] = heap;
            q.p[1] = index;
            q.p[2] = sp.cast();
            q.i[0] = i64::from(fk);
            q.u[0] = u64::from(parent_relid);
            q.i[1] = i64::from(parent_key);
            cn_op(7, &mut q)?;
            if q.b[0] {
                if q.i[2] >= 0 {
                    unsafe { *found_out = q.i[2] as c_int };
                }
                let pidx = q.u[1] as u32;
                unsafe {
                    *pidx_out = pidx;
                    *out_c = if pidx != 0 { ci as c_int } else { -1 };
                }
                return Ok(());
            }
        }
        Ok(())
    })
}

/// Rust driver for `sift_conn_auto`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_auto(
    heap: *mut c_void,
    index: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut init = CpgCall::default();
        init.p[0] = heap;
        init.p[1] = index;
        cn_op(8, &mut init)?;
        if !init.b[0] {
            return Ok(());
        }
        let nfks = init.i[0].max(0) as usize;
        let fks =
            unsafe { crate::guard::opt_slice(init.p[2].cast::<*mut c_void>(), nfks) }.to_vec();
        let mut used: Vec<i16> = Vec::new();
        let mut text = String::new();
        let mut n = 0usize;
        for fk in fks {
            if n == SIFT_CONN_MAX_CONNECTIONS {
                break;
            }
            let mut one = CpgCall::default();
            one.p[0] = heap;
            one.p[1] = index;
            one.p[2] = fk;
            cn_op(9, &mut one)?;
            let fkatt = one.i[0] as i16;
            if used.contains(&fkatt) {
                continue;
            }
            if !one.b[0] {
                let mut logc = CpgCall::default();
                logc.p[0] = index;
                logc.p[1] = one.p[3];
                logc.p[2] = one.p[4];
                logc.b[0] = one.b[1];
                cn_op(10, &mut logc)?;
                continue;
            }
            used.push(fkatt);
            if n > 0 {
                text.push_str("; ");
            }
            text.push_str(cstr(one.p[5].cast()));
            n += 1;
            let mut say = CpgCall::default();
            say.p[0] = index;
            say.p[1] = one.p[3];
            say.p[2] = one.p[4];
            say.b[0] = true;
            cn_op(11, &mut say)?;
        }
        if n > 0 {
            let full = CString::new(format!("auto: {text}")).unwrap_or_default();
            let mut set = CpgCall::default();
            set.p[0] = index;
            set.p[1] = full.as_ptr().cast_mut().cast();
            cn_op(12, &mut set)?;
        }
        Ok(())
    })
}

/// Rust driver for `sift_conn_enable`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_enable(
    heap: *mut c_void,
    index: *mut c_void,
    read_after: bool,
    tag_att: i16,
    out_lineage: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut chk = CpgCall::default();
        chk.p[0] = heap;
        chk.p[1] = index;
        chk.i[0] = i64::from(tag_att);
        cn_op(13, &mut chk)?;
        if chk.b[0] {
            let mut cgen = SiftConnGenC::default();
            let mut ok = false;
            host_try(|heb| unsafe { sift_rs_conn_gen(index, &mut cgen, &mut ok, heb) })?;
            if ok && chk.b[1] {
                unsafe { *out_lineage = cgen.lineage };
                return Ok(());
            }
        }
        let mut mk = CpgCall::default();
        mk.p[0] = heap;
        mk.p[1] = index;
        mk.b[0] = read_after;
        mk.i[0] = i64::from(tag_att);
        cn_op(14, &mut mk)?;
        unsafe { *out_lineage = mk.u[0] };
        Ok(())
    })
}

fn with_conn_dir<F>(index: *mut c_void, mut f: F) -> Result<(), SiftError>
where
    F: FnMut(*const SiftSegEntry, usize, u32) -> Result<(), SiftError>,
{
    let mut d = CpgCall::default();
    d.p[0] = index;
    cn_op(15, &mut d)?;
    let step = f(
        d.p[2].cast::<SiftSegEntry>(),
        d.i[0].max(0) as usize,
        d.u[0] as u32,
    );
    let mut fr = CpgCall::default();
    fr.p[0] = d.p[1];
    let fr_res = cn_op(16, &mut fr);
    step?;
    fr_res
}

/// Rust driver for `sift_conn_horizon`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_horizon(
    index: *mut c_void,
    out_hz: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut hz = 0u32;
        with_conn_dir(index, |segs, nsegs, inserted| {
            hz = inserted;
            for i in 0..nsegs {
                let mut is_wb = false;
                let mut rows = 0u64;
                host_try(|heb| unsafe {
                    sift_r3_conn_wbuf_rows(index, segs.add(i), &mut is_wb, &mut rows, heb)
                })?;
                if is_wb {
                    hz = hz.wrapping_add(rows as u32);
                }
            }
            Ok(())
        })?;
        unsafe { *out_hz = hz };
        Ok(())
    })
}

/// Rust driver for `r3_f1_fill` SRF.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_fill_srf(
    index: *mut c_void,
    fcinfo: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut init = CpgCall::default();
        init.p[0] = fcinfo;
        cn_op(17, &mut init)?;
        let specs = conn_specs(index)?;
        let nspecs = if specs.is_null() {
            0usize
        } else {
            unsafe { (*specs).n.max(0) as usize }.min(SIFT_CONN_MAX_CONNECTIONS)
        };
        let mut segments = 0i64;
        let mut filled = [0i64; SIFT_CONN_MAX_CONNECTIONS];
        if nspecs > 0 {
            let mut d = CpgCall::default();
            d.p[0] = index;
            cn_op(18, &mut d)?;
            let (segs, nsegs, mcxt) = (
                d.p[1].cast::<SiftSegEntry>(),
                d.i[0].max(0) as usize,
                d.p[2].cast::<HostMemCtx>(),
            );
            for i in 0..nsegs {
                let e = unsafe { &*segs.add(i) };
                if e.kind != SIFT_SEG_IMMUTABLE || (e.flags & SIFT_SEG_UNIT) != 0 {
                    continue;
                }
                let seg: *mut SiftColSegmentC = unsafe { cseg_open_impl(index, e, mcxt)? };
                segments += 1;
                let sn = unsafe { (*seg).nconn.max(0) as usize }.min(nspecs);
                for c in 0..sn {
                    if unsafe { (*seg).conn[c].lineage } != 0 {
                        filled[c] += 1;
                    }
                }
                unsafe { cseg_close_impl(seg)? };
            }
        }
        for c in 0..nspecs {
            let mut put = CpgCall::default();
            put.p[0] = fcinfo;
            put.i[0] = (c + 1) as i64;
            put.i[1] = segments;
            put.i[2] = filled[c];
            cn_op(19, &mut put)?;
        }
        Ok(())
    })
}

/// Rust helper for one `FillConn` setup step in `sift_conn_fill_begin`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_conn_fill_one(
    _index: *mut c_void,
    mcxt: *mut HostMemCtx,
    rows: u64,
    parent: *mut c_void,
    pindex: *mut c_void,
    snap: *mut c_void,
    key_att: i16,
    parent_rows: f64,
    no_horizon: bool,
    stamp_out: *mut SiftConnStampC,
    keys_out: *mut *mut c_void,
    probing_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut why: c_int = 0;
        host_try(|heb| unsafe {
            sift_rs_conn_take(
                parent,
                pindex,
                snap,
                stamp_out,
                ptr::null_mut(),
                &mut why,
                heb,
            )
        })?;
        if why != SIFT_CONN_OK {
            return Ok(());
        }
        if !no_horizon {
            let mut hz = 0u32;
            host_try(|heb| unsafe { sift_rs_conn_horizon(pindex, &mut hz, heb) })?;
            let mut sh = CpgCall::default();
            sh.p[0] = stamp_out.cast();
            sh.u[0] = u64::from(hz);
            cn_op(20, &mut sh)?;
        }
        let mut ks: *mut c_void = ptr::null_mut();
        if !sift_conn_probe_cheaper(rows, parent_rows) {
            let lim = sift_fill_list_limit();
            host_try(|heb| unsafe {
                sift_rs_conn_keyset_load(mcxt.cast(), parent, key_att, snap, lim, &mut ks, heb)
            })?;
        }
        unsafe {
            *keys_out = ks;
            *probing_out = ks.is_null();
        }
        Ok(())
    })
}

/// Rust helper for `sift_conn_stale` loop over all connections of a segment.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_conn_stale_check(
    n: c_int,
    heaps: *const *mut c_void,
    pindexes: *const *mut c_void,
    snap: *mut c_void,
    vouches: *const bool,
    lineages: *const u64,
    horizons: *const u32,
    rows: *const f64,
    seg_nconn: c_int,
    seg_conn: *const SiftConnStampC,
    stale_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        unsafe { *stale_out = false };
        for i in 0..(n.max(0) as usize) {
            if !unsafe { *vouches.add(i) } {
                continue;
            }
            let st = if (i as c_int) < seg_nconn {
                unsafe { *seg_conn.add(i) }
            } else {
                SiftConnStampC::default()
            };
            let mut one = false;
            host_try(|heb| unsafe {
                sift_rs_conn_stale_one(
                    *heaps.add(i),
                    *pindexes.add(i),
                    snap,
                    *lineages.add(i),
                    *horizons.add(i),
                    *rows.add(i),
                    &st,
                    &mut one,
                    heb,
                )
            })?;
            if one {
                unsafe { *stale_out = true };
                return Ok(());
            }
        }
        Ok(())
    })
}

/// Pure helper: apply `SIFT_CONN_STAMP_CLEAN` flag when lineage != 0 and no orphans.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_conn_fill_stamp_finalize(
    mut st: SiftConnStampC,
    orphans: bool,
) -> SiftConnStampC {
    if st.lineage != 0 && !orphans {
        st.reserved |= SIFT_CONN_STAMP_CLEAN;
    }
    st
}

/// Rust driver for `sift_conn_inserted_rows`.
///
/// # Safety
/// `index`, `stamp`, `out_rows`, and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_inserted_rows(
    index: *mut c_void,
    stamp: *const SiftConnStampC,
    out_rows: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let xmin = unsafe { (*stamp).xmin };
        let mut since = 0u64;
        with_conn_dir(index, |segs, nsegs, _| {
            for i in 0..nsegs {
                let mut e = CpgCall::default();
                e.p[0] = index;
                e.p[1] = unsafe { segs.add(i) }.cast_mut().cast();
                e.u[0] = u64::from(xmin);
                cn_op(21, &mut e)?;
                since += e.u[1];
            }
            Ok(())
        })?;
        unsafe { *out_rows = since };
        Ok(())
    })
}
