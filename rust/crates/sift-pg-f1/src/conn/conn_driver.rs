//! Rust orchestration for Format 1 connected indexes: declaration resolution,
//! auto-connect, fill/stale lifecycles, journal enablement, and fill SRF
//! (replaces non-leaf C orchestration in `src/host_pg/f1_pg_conn{,_ext}.c`).

use crate::common::host_out;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::col::{SIFT_COLD_FOUND, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_BOOL};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::bm::SiftConnStampC;
use crate::bm25::SiftSegEntry;
use crate::conn::decl::sift_conn_specs_free;
use crate::conn::fill_found::{
    sift_conn_probe_cheaper, sift_fill_list_limit, sift_rs_conn_stale_one,
};
use crate::conn::keys_probe::sift_rs_conn_keyset_load;
use crate::conn::{
    SIFT_CONN_OK, SIFT_CONN_STAMP_CLEAN, SiftConnGenC, SiftConnSpecsC, sift_rs_conn_gen,
    sift_rs_conn_take,
};
use crate::ffi_guard;
use crate::seg::SiftColSegmentC;
use crate::seg::seg_core::{cseg_close_impl, cseg_open_impl};
use crate::table::col::api::SiftColDef;

use crate::abi::consts::SIFT_COL_MAX_COLS;
use crate::consts::{SIFT_CONN_MAX_CONNECTIONS, SIFT_SEG_UNIT};
const SQLSTATE_UNDEFINED_COLUMN: u32 = ((b'4' as u32 - 48) & 0x3F)
    | (((b'2' as u32 - 48) & 0x3F) << 6)
    | (((b'7' as u32 - 48) & 0x3F) << 12)
    | (((b'0' as u32 - 48) & 0x3F) << 18)
    | (((b'3' as u32 - 48) & 0x3F) << 24);

use crate::conn::pg_conn_cpg;
use crate::conn::pg_conn_walk::sift_r3_conn_wbuf_rows;

fn cstr(p: *const c_char) -> &'static str {
    if p.is_null() {
        ""
    } else {
        // SAFETY: caller provides a valid NUL-terminated string.
        unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
    }
}

fn conn_specs(index: *mut HostRel) -> Result<*mut SiftConnSpecsC, SiftError> {
    let mut c = pg_conn_cpg::ReadSpecs {
        arg0: index.cast(),
        ..Default::default()
    };
    unsafe { c.execute() }?;
    Ok(c.arg1.cast())
}

fn connect_each(
    heap: *mut HostRel,
    index: *mut HostRel,
    specs: *mut SiftConnSpecsC,
    start: bool,
) -> Result<(), SiftError> {
    let mut c = pg_conn_cpg::ParentRelations {
        arg0: heap.cast(),
        arg1: index.cast(),
        arg2: specs.cast(),
        ..Default::default()
    };
    unsafe { c.execute() }?;
    let n = c.number0.max(0) as usize;
    let tables = unsafe { crate::guard::opt_slice(c.arg3.cast::<u32>(), n) }.to_vec();
    let indexes = unsafe { crate::guard::opt_slice(c.arg4.cast::<u32>(), n) }.to_vec();
    let mut seen: Vec<u32> = Vec::with_capacity(n);
    for i in 0..n {
        let mut step = pg_conn_cpg::OpenParent {
            arg0: index.cast(),
            value0: u64::from(tables[i]),
            value1: u64::from(indexes[i]),
            flag0: start,
            ..Default::default()
        };
        unsafe { step.execute() }?;
        if !start {
            seen.push(indexes[i]);
        }
    }
    // SAFETY: `specs` was allocated by `conn_specs`.
    unsafe { sift_conn_specs_free(specs) };
    if !start {
        let mut dr = pg_conn_cpg::DropParents {
            arg0: index.cast(),
            ..Default::default()
        };
        dr.arg1 = if seen.is_empty() {
            ptr::null_mut()
        } else {
            seen.as_mut_ptr().cast()
        };
        dr.number0 = seen.len() as i64;
        unsafe { dr.execute() }?;
    }
    Ok(())
}

/// Rust driver for `sift_conn_resolve`, `sift_conn_start`, and `sift_conn_alter`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_conn_lifecycle(
    mode: c_int,
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<(), SiftError> {
    let mut h = heap;
    if mode == 2 {
        let mut o = pg_conn_cpg::OpenTable {
            arg0: index.cast(),
            ..Default::default()
        };
        unsafe { o.execute() }?;
        h = o.arg1.cast();
    }
    let step = (|| -> Result<(), SiftError> {
        if mode == 0 || mode == 2 {
            let s = conn_specs(index)?;
            if s.is_null() {
                let mut dr = pg_conn_cpg::DropParents {
                    arg0: index.cast(),
                    ..Default::default()
                };
                unsafe { dr.execute() }?;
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
        let mut cl = pg_conn_cpg::CloseTable {
            arg0: h.cast(),
            ..Default::default()
        };
        let cl_res = unsafe { cl.execute() };
        step?;
        return cl_res;
    }
    step
}

/// Rust driver for `sift_conn_leaves`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_conn_leaves(
    index: *mut HostRel,
    defs: *mut SiftColDef,
    mut n: c_int,
    max: c_int,
    found: *mut c_int,
    nconn: *mut c_int,
    out_n: *mut c_int,
) -> Result<(), SiftError> {
    // SAFETY: `nconn` is writable.
    unsafe { *nconn = 0 };
    let specs = conn_specs(index)?;
    if specs.is_null() {
        unsafe { *out_n = n };
        return Ok(());
    }
    let sn = unsafe { (*specs).n };
    let lim = max.min(SIFT_COL_MAX_COLS as i32);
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
        let mut q = pg_conn_cpg::CheckIndex {
            arg0: index.cast(),
            arg1: sp.fk.cast(),
            ..Default::default()
        };
        unsafe { q.execute() }?;
        let fk = q.number0 as i16;
        if fk == 0 {
            let fks = cstr(sp.fk);
            return Err(SiftError::HostSqlState {
                sqlstate: SQLSTATE_UNDEFINED_COLUMN,
                msg: format!("connect: \"{fks}\" is not a column of this index"),
                detail: String::new(),
                hint: "Name the column of the index that holds the key of the parent table.".into(),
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
                path: q.arg2.cast(),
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
}

/// Rust driver for `sift_conn_find`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_conn_find(
    heap: *mut HostRel,
    index: *mut HostRel,
    fk: i16,
    parent_relid: u32,
    parent_key: i16,
    found_out: *mut c_int,
    pidx_out: *mut u32,
    out_c: *mut c_int,
) -> Result<(), SiftError> {
    unsafe { *out_c = -1 };
    let specs = conn_specs(index)?;
    if specs.is_null() {
        return Ok(());
    }
    let sn = unsafe { (*specs).n.max(0) as usize };
    for ci in 0..sn {
        let sp = unsafe { (*specs).c[ci] };
        let mut q = pg_conn_cpg::ConnectionKeys {
            arg0: heap.cast(),
            arg1: index.cast(),
            arg2: sp.cast(),
            number0: i64::from(fk),
            value0: u64::from(parent_relid),
            number1: i64::from(parent_key),
            ..Default::default()
        };
        unsafe { q.execute() }?;
        if q.flag0 {
            if q.number2 >= 0 {
                unsafe { *found_out = q.number2 as c_int };
            }
            let pidx = q.value1 as u32;
            unsafe {
                *pidx_out = pidx;
                *out_c = if pidx != 0 { ci as c_int } else { -1 };
            }
            return Ok(());
        }
    }
    Ok(())
}

/// Rust driver for `sift_conn_auto`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_conn_auto(heap: *mut HostRel, index: *mut HostRel) -> Result<(), SiftError> {
    let mut init = pg_conn_cpg::ParentInfo {
        arg0: heap.cast(),
        arg1: index.cast(),
        ..Default::default()
    };
    unsafe { init.execute() }?;
    if !init.flag0 {
        return Ok(());
    }
    let nfks = init.number0.max(0) as usize;
    let fks = unsafe { crate::guard::opt_slice(init.arg2.cast::<*mut c_void>(), nfks) }.to_vec();
    let mut used: Vec<i16> = Vec::new();
    let mut text = String::new();
    let mut n = 0usize;
    for fk in fks {
        if n == SIFT_CONN_MAX_CONNECTIONS {
            break;
        }
        let mut one = pg_conn_cpg::ForeignKey {
            arg0: heap.cast(),
            arg1: index.cast(),
            arg2: fk.cast(),
            ..Default::default()
        };
        unsafe { one.execute() }?;
        let fkatt = one.number0 as i16;
        if used.contains(&fkatt) {
            continue;
        }
        if !one.flag0 {
            let mut logc = pg_conn_cpg::LogConnection {
                arg0: index.cast(),
                arg1: one.arg3.cast(),
                arg2: one.arg4.cast(),
                flag0: one.flag1,
                ..Default::default()
            };
            unsafe { logc.execute() }?;
            continue;
        }
        used.push(fkatt);
        if n > 0 {
            text.push_str("; ");
        }
        text.push_str(cstr(one.arg5.cast()));
        n += 1;
        let mut say = pg_conn_cpg::ExplainConnection {
            arg0: index.cast(),
            arg1: one.arg3.cast(),
            arg2: one.arg4.cast(),
            ..Default::default()
        };
        unsafe { say.execute() }?;
    }
    if n > 0 {
        let full = CString::new(format!("auto: {text}")).unwrap_or_default();
        let mut set = pg_conn_cpg::SetOptions {
            arg0: index.cast(),
            arg1: (full.as_ptr().cast_mut()).cast(),
            ..Default::default()
        };
        unsafe { set.execute() }?;
    }
    Ok(())
}

/// Rust driver for `sift_conn_enable`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_conn_enable(
    heap: *mut HostRel,
    index: *mut HostRel,
    read_after: bool,
    tag_att: i16,
    out_lineage: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut chk = pg_conn_cpg::CheckKey {
            arg0: heap.cast(),
            arg1: index.cast(),
            number0: i64::from(tag_att),
            ..Default::default()
        };
        unsafe { chk.execute() }?;
        if chk.flag0 {
            let mut cgen = SiftConnGenC::default();
            let ok = host_out(false, |output, err| unsafe {
                sift_rs_conn_gen(index, &mut cgen, output, err)
            })?;
            if ok && chk.flag1 {
                unsafe { *out_lineage = cgen.lineage };
                return Ok(());
            }
        }
        let mut mk = pg_conn_cpg::CreateJournal {
            arg0: heap.cast(),
            arg1: index.cast(),
            flag0: read_after,
            number0: i64::from(tag_att),
            ..Default::default()
        };
        unsafe { mk.execute() }?;
        unsafe { *out_lineage = mk.value0 };
        Ok(())
    })
}

fn with_conn_dir<F>(index: *mut HostRel, mut f: F) -> Result<(), SiftError>
where
    F: FnMut(*const SiftSegEntry, usize, u32) -> Result<(), SiftError>,
{
    let mut d = pg_conn_cpg::DirectorySnapshot {
        arg0: index.cast(),
        ..Default::default()
    };
    unsafe { d.execute() }?;
    let step = f(
        d.arg2.cast::<SiftSegEntry>(),
        d.number0.max(0) as usize,
        d.value0 as u32,
    );
    let mut fr = pg_conn_cpg::FreeDirectory {
        arg0: d.arg1.cast(),
        ..Default::default()
    };
    let fr_res = unsafe { fr.execute() };
    step?;
    fr_res
}

/// Rust driver for `sift_conn_horizon`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_conn_horizon(index: *mut HostRel, out_hz: *mut u32) -> Result<(), SiftError> {
    let mut hz = 0u32;
    with_conn_dir(index, |segs, nsegs, inserted| {
        hz = inserted;
        for i in 0..nsegs {
            let mut is_wb = false;
            let mut rows = 0u64;
            unsafe { sift_r3_conn_wbuf_rows(index, segs.add(i), &mut is_wb, &mut rows) }?;
            if is_wb {
                hz = hz.wrapping_add(rows as u32);
            }
        }
        Ok(())
    })?;
    unsafe { *out_hz = hz };
    Ok(())
}

/// Rust driver for `f1_fill` SRF.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_conn_fill_srf(
    index: *mut HostRel,
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<(), SiftError> {
    let mut init = pg_conn_cpg::EnableArgs {
        arg0: fcinfo.cast(),
        ..Default::default()
    };
    unsafe { init.execute() }?;
    let specs = conn_specs(index)?;
    let nspecs = if specs.is_null() {
        0usize
    } else {
        unsafe { (*specs).n.max(0) as usize }.min(SIFT_CONN_MAX_CONNECTIONS)
    };
    let mut segments = 0i64;
    let mut filled = [0i64; SIFT_CONN_MAX_CONNECTIONS];
    if nspecs > 0 {
        let mut d = pg_conn_cpg::ReadDirectory {
            arg0: index.cast(),
            ..Default::default()
        };
        unsafe { d.execute() }?;
        let (segs, nsegs, mcxt) = (
            d.arg1.cast::<SiftSegEntry>(),
            d.number0.max(0) as usize,
            d.arg2.cast::<HostMemCtx>(),
        );
        for e in unsafe { sift_pg_base::guard::opt_slice(segs, nsegs) } {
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
        let mut put = pg_conn_cpg::StampInfo {
            arg0: fcinfo.cast(),
            number0: (c + 1) as i64,
            number1: segments,
            number2: filled[c],
            ..Default::default()
        };
        unsafe { put.execute() }?;
    }
    Ok(())
}

/// Rust helper for one `FillConn` setup step in `sift_conn_fill_begin`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_conn_fill_one(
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
    probing_out: &mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let why: c_int = host_out(0, |output, err| unsafe {
            sift_rs_conn_take(
                parent.cast(),
                pindex.cast(),
                snap,
                stamp_out,
                ptr::null_mut(),
                output,
                err,
            )
        })?;
        if why != SIFT_CONN_OK {
            return Ok(());
        }
        if !no_horizon {
            let mut hz = 0u32;
            unsafe { sift_rs_conn_horizon(pindex.cast(), &mut hz) }?;
            let mut sh = pg_conn_cpg::StampUpdate {
                arg0: stamp_out.cast(),
                value0: u64::from(hz),
            };
            unsafe { sh.execute() }?;
        }
        let mut ks: *mut c_void = ptr::null_mut();
        if !sift_conn_probe_cheaper(rows, parent_rows) {
            let lim = sift_fill_list_limit();
            unsafe { sift_rs_conn_keyset_load(mcxt.cast(), parent, key_att, snap, lim, &mut ks) }?;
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
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_conn_stale_check(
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
            unsafe {
                sift_rs_conn_stale_one(
                    (*heaps.add(i)).cast(),
                    *pindexes.add(i),
                    snap,
                    *lineages.add(i),
                    *horizons.add(i),
                    *rows.add(i),
                    &st,
                    &mut one,
                )
            }?;
            if one {
                unsafe { *stale_out = true };
                return Ok(());
            }
        }
        Ok(())
    })
}

/// Pure helper: apply `SIFT_CONN_STAMP_CLEAN` flag when lineage != 0 and no orphans.
pub fn sift_rs_conn_fill_stamp_finalize(mut st: SiftConnStampC, orphans: bool) -> SiftConnStampC {
    if st.lineage != 0 && !orphans {
        st.reserved |= SIFT_CONN_STAMP_CLEAN;
    }
    st
}

/// Rust driver for `sift_conn_inserted_rows`.
///
/// # Safety
/// `index`, `stamp`, `out_rows`, and `eb` must be valid.
pub unsafe extern "C" fn sift_rs_conn_inserted_rows(
    index: *mut HostRel,
    stamp: *const SiftConnStampC,
    out_rows: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let xmin = unsafe { (*stamp).xmin };
        let mut since = 0u64;
        with_conn_dir(index, |segs, nsegs, _| {
            for i in 0..nsegs {
                let mut e = pg_conn_cpg::TrackSegment {
                    arg0: index.cast(),
                    arg1: unsafe { segs.add(i) }.cast_mut().cast(),
                    value0: u64::from(xmin),
                    ..Default::default()
                };
                unsafe { e.execute() }?;
                since += e.value1;
            }
            Ok(())
        })?;
        unsafe { *out_rows = since };
        Ok(())
    })
}
