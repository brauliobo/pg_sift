use crate::abi::bm::SiftConnStampC;
use crate::abi::consts::SIFT_COL_MAX_COLS;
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
use crate::consts::{SIFT_CONN_MAX_CONNECTIONS, SIFT_SEG_UNIT};
use crate::seg::SiftColSegmentC;
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::table::col::api::SiftColDef;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::{SIFT_COLD_FOUND, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_BOOL};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use std::ffi::CString;
const SQLSTATE_UNDEFINED_COLUMN: u32 = ((b'4' as u32 - 48) & 0x3F)
    | (((b'2' as u32 - 48) & 0x3F) << 6)
    | (((b'7' as u32 - 48) & 0x3F) << 12)
    | (((b'0' as u32 - 48) & 0x3F) << 18)
    | (((b'3' as u32 - 48) & 0x3F) << 24);
use crate::conn::pg::cpg;
use crate::conn::pg::walk::sift_r3_conn_wbuf_rows;
fn cstr(p: *const c_char) -> &'static str {
    if p.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
    }
}
fn conn_specs(index: *mut HostRel) -> Result<*mut SiftConnSpecsC, SiftError> {
    unsafe { crate::conn::pg::io::conn_specs_impl(index) }
}
fn connect_each(
    heap: *mut HostRel,
    index: *mut HostRel,
    specs: *mut SiftConnSpecsC,
    start: bool,
) -> Result<(), SiftError> {
    let (tables, indexes) = unsafe { cpg::parent_relations(heap, index, specs)? };
    let mut seen: Vec<u32> = Vec::with_capacity(tables.len());
    for (&tbl, &idx) in tables.iter().zip(&indexes) {
        unsafe { cpg::open_parent(index, tbl, idx, start)? };
        if !start {
            seen.push(idx);
        }
    }
    unsafe { sift_conn_specs_free(specs) };
    if !start {
        unsafe { cpg::drop_parents(index, &seen)? };
    }
    Ok(())
}
pub unsafe fn sift_rs_conn_lifecycle(
    mode: c_int,
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<(), SiftError> {
    let h = if mode == 2 {
        unsafe { cpg::open_table_of(index)? }
    } else {
        heap
    };
    let step = (|| -> Result<(), SiftError> {
        if mode == 0 || mode == 2 {
            let s = conn_specs(index)?;
            if s.is_null() {
                unsafe { cpg::drop_parents(index, &[])? };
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
        let cl_res =
            unsafe { crate::root::pg_callbacks::table_close(h, crate::abi::consts::NO_LOCK) };
        step?;
        return cl_res;
    }
    step
}
pub unsafe fn sift_rs_conn_leaves(
    index: *mut HostRel,
    defs: *mut SiftColDef,
    mut n: c_int,
    max: c_int,
    found: *mut c_int,
    nconn: *mut c_int,
    out_n: *mut c_int,
) -> Result<(), SiftError> {
    unsafe { *nconn = 0 };
    let specs = conn_specs(index)?;
    if specs.is_null() {
        unsafe { *out_n = n };
        return Ok(());
    }
    let sn = unsafe { (*specs).n };
    let lim = max.min(SIFT_COL_MAX_COLS as i32);
    if n + sn > lim {
        return Err(SiftError::limit(
            format!("an index with connections holds at most {lim} columns"),
            "Leave out the columns the queries do not read, or create several indexes.",
        ));
    }
    let mut nc: c_int = 0;
    for ci in 0..(sn.max(0) as usize) {
        let sp = unsafe { &*(*specs).c[ci] };
        let (fk, path) = unsafe { cpg::check_index(index, sp.fk)? };
        if fk == 0 {
            let fks = cstr(sp.fk);
            return Err(SiftError::new(sift_host::SiftErrorKind::HostSqlState {
                sqlstate: SQLSTATE_UNDEFINED_COLUMN,
                msg: format!("connect: \"{fks}\" is not a column of this index"),
                detail: String::new(),
                hint: "Name the column of the index that holds the key of the parent table.".into(),
            }));
        }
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
                path,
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
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_conn_find(
    heap: *mut HostRel,
    index: *mut HostRel,
    fk: i16,
    parent_relid: u32,
    parent_key: i16,
    found_out: &mut c_int,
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
        let sp = unsafe { &*(*specs).c[ci] };
        if let Some((found_col, pidx)) =
            unsafe { cpg::connection_keys(heap, index, sp, fk, parent_relid, parent_key)? }
        {
            if found_col >= 0 {
                *found_out = found_col;
            }
            unsafe {
                *pidx_out = pidx;
                *out_c = if pidx != 0 { ci as i32 } else { -1 };
            }
            return Ok(());
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_conn_auto(heap: *mut HostRel, index: *mut HostRel) -> Result<(), SiftError> {
    let Some(fks) = (unsafe { cpg::parent_info(heap, index)? }) else {
        return Ok(());
    };
    let mut used: Vec<i16> = Vec::new();
    let mut text = String::new();
    let mut n = 0usize;
    for fk in fks {
        if n == SIFT_CONN_MAX_CONNECTIONS {
            break;
        }
        let one = unsafe { cpg::inspect_foreign_key(heap, index, fk)? };
        if used.contains(&one.fkatt) {
            continue;
        }
        if !one.ok {
            unsafe { cpg::log_connection(index, one.conname, one.spec_or_why.cast(), one.say)? };
            continue;
        }
        used.push(one.fkatt);
        if n > 0 {
            text.push_str("; ");
        }
        text.push_str(cstr(one.text));
        n += 1;
        unsafe { cpg::explain_connection(index, one.conname, &*one.spec_or_why.cast())? };
    }
    if n > 0 {
        let full = CString::new(format!("auto: {text}")).unwrap_or_default();
        unsafe { cpg::set_connect_option(index, full.as_ptr())? };
    }
    Ok(())
}
pub unsafe fn sift_rs_conn_enable(
    heap: *mut HostRel,
    index: *mut HostRel,
    read_after: bool,
    tag_att: i16,
    out_lineage: *mut u64,
) -> Result<(), SiftError> {
    let (has_children, tag_ok) = unsafe { cpg::check_key_for_enable(heap, index, tag_att)? };
    if has_children {
        let mut cgen = SiftConnGenC::default();
        let ok = sift_pg_base::guard::result_out(false, |output| unsafe {
            sift_rs_conn_gen(index, &mut cgen, output)
        })?;
        if ok && tag_ok {
            unsafe { *out_lineage = cgen.lineage };
            return Ok(());
        }
    }
    let lin = unsafe { cpg::create_journal(heap, index, read_after, tag_att)? };
    unsafe { *out_lineage = lin };
    Ok(())
}
fn with_conn_dir<F>(index: *mut HostRel, mut f: F) -> Result<(), SiftError>
where
    F: FnMut(*const SiftSegEntry, usize, u32) -> Result<(), SiftError>,
{
    let (snap, segs, nsegs, inserted) = unsafe { cpg::directory_snapshot(index)? };
    let step = f(segs, nsegs, inserted);
    if !snap.is_null() {
        unsafe { crate::execution_kernels::sift_dir_free(snap.cast()) };
    }
    step
}
pub unsafe fn sift_rs_conn_horizon(index: *mut HostRel, out_hz: *mut u32) -> Result<(), SiftError> {
    unsafe {
        let mut hz = 0u32;
        with_conn_dir(index, |segs, nsegs, inserted| {
            hz = inserted;
            for i in 0..nsegs {
                let (mut is_wb, mut rows) = (false, 0u64);
                sift_r3_conn_wbuf_rows(index, segs.add(i), &mut is_wb, &mut rows)?;
                if is_wb {
                    hz = hz.wrapping_add(rows as u32);
                }
            }
            Ok(())
        })?;
        *out_hz = hz;
        Ok(())
    }
}
pub unsafe fn sift_rs_conn_fill_srf(
    index: *mut HostRel,
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<(), SiftError> {
    unsafe { cpg::init_fill_srf(fcinfo)? };
    let specs = conn_specs(index)?;
    let nspecs = if specs.is_null() {
        0usize
    } else {
        unsafe { (*specs).n.max(0) as usize }.min(SIFT_CONN_MAX_CONNECTIONS)
    };
    let mut segments = 0i64;
    let mut filled = [0i64; SIFT_CONN_MAX_CONNECTIONS];
    if nspecs > 0 {
        let (_, segs, nsegs, _, _, _, _, _, _) =
            unsafe { crate::root::pg_callbacks::dir_read_snap(index, 0, false, false)? };
        let mcxt = unsafe { crate::root::pg_callbacks::cur_mcxt() };
        for e in unsafe { sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) } {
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
    for (c, &f) in filled.iter().enumerate().take(nspecs) {
        unsafe { cpg::put_fill_srf_row(fcinfo, (c + 1) as i32, segments, f)? };
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_conn_fill_one(
    _index: *mut c_void,
    mcxt: *mut HostMemCtx,
    rows: u64,
    parent: *mut c_void,
    pindex: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    key_att: i16,
    parent_rows: f64,
    no_horizon: bool,
    stamp_out: *mut SiftConnStampC,
    keys_out: &mut *mut c_void,
    probing_out: &mut bool,
) -> Result<(), SiftError> {
    let why: c_int = sift_pg_base::guard::result_out(0, |output| unsafe {
        sift_rs_conn_take(
            parent.cast(),
            pindex.cast(),
            snap,
            stamp_out,
            ptr::null_mut(),
            output,
        )
    })?;
    if why != SIFT_CONN_OK {
        return Ok(());
    }
    if !no_horizon {
        let mut hz = 0u32;
        unsafe { sift_rs_conn_horizon(pindex.cast(), &mut hz) }?;
        unsafe { cpg::set_stamp_horizon(stamp_out, hz)? };
    }
    let mut ks = ptr::null_mut();
    if !sift_conn_probe_cheaper(rows, parent_rows) {
        let lim = sift_fill_list_limit();
        unsafe { sift_rs_conn_keyset_load(mcxt, parent, key_att, snap, lim, &mut ks) }?;
    }
    *keys_out = ks;
    *probing_out = ks.is_null();
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_conn_stale_check(
    n: c_int,
    heaps: *const *mut c_void,
    pindexes: *const *mut c_void,
    snap: *mut sift_abi::HostSnap,
    vouches: *const bool,
    lineages: *const u64,
    horizons: *const u32,
    rows: *const f64,
    seg_nconn: c_int,
    seg_conn: *const SiftConnStampC,
    stale_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        *stale_out = false;
        for i in 0..(n.max(0) as usize) {
            if !(*vouches.add(i)) {
                continue;
            }
            let st = if (i as i32) < seg_nconn {
                *seg_conn.add(i)
            } else {
                SiftConnStampC::default()
            };
            let mut one = false;
            sift_rs_conn_stale_one(
                (*heaps.add(i)).cast(),
                *pindexes.add(i),
                snap,
                *lineages.add(i),
                *horizons.add(i),
                *rows.add(i),
                &st,
                &mut one,
            )?;
            if one {
                *stale_out = true;
                return Ok(());
            }
        }
        Ok(())
    }
}
pub fn sift_rs_conn_fill_stamp_finalize(mut st: SiftConnStampC, orphans: bool) -> SiftConnStampC {
    if st.lineage != 0 && !orphans {
        st.reserved |= SIFT_CONN_STAMP_CLEAN;
    }
    st
}
pub unsafe fn sift_rs_conn_inserted_rows(
    index: *mut HostRel,
    stamp: *const SiftConnStampC,
    out_rows: *mut u64,
) -> Result<(), SiftError> {
    let xmin = unsafe { (*stamp).xmin };
    let mut since = 0u64;
    with_conn_dir(index, |segs, nsegs, _| {
        for i in 0..nsegs {
            since += unsafe { cpg::track_segment_inserted(index, segs.add(i), xmin)? };
        }
        Ok(())
    })?;
    unsafe { *out_rows = since };
    Ok(())
}
