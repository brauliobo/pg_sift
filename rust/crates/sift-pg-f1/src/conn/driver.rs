use crate::abi::bm::SiftConnStampC;
use crate::abi::consts::SIFT_COL_MAX_COLS;
use crate::bm25::SiftSegEntry;
use crate::conn::decl::sift_conn_specs_free;
use crate::conn::fill_found::{sift_conn_probe_cheaper, sift_fill_list_limit};
use crate::conn::keys_probe::sift_rs_conn_keyset_load;
use crate::conn::{
    SIFT_CONN_OK, SIFT_CONN_STAMP_CLEAN, SiftConnGenC, SiftConnSpecsC, sift_rs_conn_gen, sift_rs_conn_take,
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
use sift_pg_base::guard::opt_slice;
use std::ffi::CString;
const SQLSTATE_UNDEFINED_COLUMN: u32 = ((b'4' as u32 - 48) & 0x3F)
    | (((b'2' as u32 - 48) & 0x3F) << 6)
    | (((b'7' as u32 - 48) & 0x3F) << 12)
    | (((b'0' as u32 - 48) & 0x3F) << 18)
    | (((b'3' as u32 - 48) & 0x3F) << 24);
use crate::conn::pg::cpg;
use crate::conn::pg::walk::sift_r3_conn_wbuf_rows;
fn cstr(p: *const c_char) -> &'static str {
    if p.is_null() { "" } else { unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("") }
}
fn conn_specs(index: &HostRel) -> Result<*mut SiftConnSpecsC, SiftError> {
    crate::conn::pg::io::conn_specs_impl(index)
}
fn connect_each(heap: &HostRel, index: &HostRel, specs: *mut SiftConnSpecsC, start: bool) -> Result<(), SiftError> {
    let (tables, indexes) = unsafe { cpg::parent_relations(heap, index, specs)? };
    let mut seen: Vec<u32> = Vec::with_capacity(tables.len());
    for (&tbl, &idx) in tables.iter().zip(&indexes) {
        cpg::open_parent(index, tbl, idx, start)?;
        if !start {
            seen.push(idx);
        }
    }
    unsafe { sift_conn_specs_free(specs) };
    if !start {
        cpg::drop_parents(index, &seen)?;
    }
    Ok(())
}
pub unsafe fn sift_rs_conn_lifecycle(mode: c_int, heap: *mut HostRel, index: *mut HostRel) -> Result<(), SiftError> {
    let index_r = unsafe { &*index };
    let h = if mode == 2 { cpg::open_table_of(index_r)? } else { heap };
    let step = (|| -> Result<(), SiftError> {
        if mode == 0 || mode == 2 {
            let s = conn_specs(index_r)?;
            if s.is_null() {
                cpg::drop_parents(index_r, &[])?;
            } else {
                connect_each(unsafe { &*h }, index_r, s, false)?;
            }
        }
        if mode == 1 || mode == 2 {
            let s = conn_specs(index_r)?;
            if !s.is_null() {
                connect_each(unsafe { &*h }, index_r, s, true)?;
            }
        }
        Ok(())
    })();
    if mode == 2 {
        let cl_res = unsafe { crate::root::pg_callbacks::table_close(h, crate::abi::consts::NO_LOCK) };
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
    let index_r = unsafe { &*index };
    let specs = conn_specs(index_r)?;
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
        let fk_cs = if sp.fk.is_null() { c"" } else { unsafe { CStr::from_ptr(sp.fk) } };
        let (fk, path) = cpg::check_index(index_r, fk_cs)?;
        if fk == 0 {
            let fks = cstr(sp.fk);
            return Err(SiftError::host_sqlstate(
                SQLSTATE_UNDEFINED_COLUMN,
                format!("connect: \"{fks}\" is not a column of this index"),
            )
            .with_hint("Name the column of the index that holds the key of the parent table."));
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
    let (heap_r, index_r) = unsafe { (&*heap, &*index) };
    let specs = conn_specs(index_r)?;
    if specs.is_null() {
        return Ok(());
    }
    let sn = unsafe { (*specs).n.max(0) as usize };
    for ci in 0..sn {
        let sp = unsafe { &*(*specs).c[ci] };
        if let Some((found_col, pidx)) = cpg::connection_keys(heap_r, index_r, sp, fk, parent_relid, parent_key)? {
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
    let (heap_r, index_r) = unsafe { (&*heap, &*index) };
    let Some(fks) = cpg::parent_info(heap_r, index_r)? else {
        return Ok(());
    };
    let mut used: Vec<i16> = Vec::new();
    let mut text = String::new();
    let mut n = 0usize;
    for fk in fks {
        if n == SIFT_CONN_MAX_CONNECTIONS {
            break;
        }
        let one = unsafe { cpg::inspect_foreign_key(heap_r, index_r, fk)? };
        if used.contains(&one.fkatt) {
            continue;
        }
        if !one.ok {
            cpg::log_connection(index_r, cstr(one.conname), cstr(one.spec_or_why.cast()), one.say)?;
            continue;
        }
        used.push(one.fkatt);
        if n > 0 {
            text.push_str("; ");
        }
        text.push_str(cstr(one.text));
        n += 1;
        cpg::explain_connection(index_r, cstr(one.conname), unsafe { &*one.spec_or_why.cast() })?;
    }
    if n > 0 {
        let full = CString::new(format!("auto: {text}")).unwrap_or_default();
        cpg::set_connect_option(index_r, &full)?;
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
    let (heap_r, index_r) = unsafe { (&*heap, &*index) };
    let (has_children, tag_ok) = cpg::check_key_for_enable(heap_r, index_r, tag_att)?;
    if has_children {
        let mut cgen = SiftConnGenC::default();
        let ok =
            sift_pg_base::guard::result_out(false, |output| unsafe { sift_rs_conn_gen(index, &mut cgen, output) })?;
        if ok && tag_ok {
            unsafe { *out_lineage = cgen.lineage };
            return Ok(());
        }
    }
    let lin = cpg::create_journal(heap_r, index_r, read_after, tag_att)?;
    unsafe { *out_lineage = lin };
    Ok(())
}
/// The result of `read` on the segments of an index and the number of its last insert.
fn with_directory<T>(
    index: &HostRel,
    read: impl FnOnce(&[SiftSegEntry], u32) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let (snap, segs, nsegs, inserted) = cpg::directory_snapshot(index)?;
    let result = read(unsafe { opt_slice(segs, nsegs) }, inserted);
    if !snap.is_null() {
        unsafe { crate::execution_kernels::sift_dir_free(snap.cast()) };
    }
    result
}
/// The number of rows that were ever inserted into `index`, modulo 2^32.
///
/// # Safety
/// `index` is an open Format 1 index.
pub(crate) unsafe fn insert_horizon(index: *mut HostRel) -> Result<u32, SiftError> {
    let index_r = unsafe { &*index };
    with_directory(index_r, |segments, inserted| {
        segments.iter().try_fold(inserted, |horizon, segment| {
            let buffered = unsafe { sift_r3_conn_wbuf_rows(index, segment)? };
            Ok(horizon.wrapping_add(buffered.unwrap_or(0) as u32))
        })
    })
}
pub unsafe fn sift_rs_conn_fill_srf(index: *mut HostRel, fcinfo: *mut sift_abi::HostCallInfo) -> Result<(), SiftError> {
    let (index_r, fc) = unsafe { (&*index, &*fcinfo) };
    cpg::init_fill_srf(fc)?;
    let specs = conn_specs(index_r)?;
    let nspecs =
        if specs.is_null() { 0usize } else { unsafe { (*specs).n.max(0) as usize }.min(SIFT_CONN_MAX_CONNECTIONS) };
    let mut segments = 0i64;
    let mut filled = [0i64; SIFT_CONN_MAX_CONNECTIONS];
    if nspecs > 0 {
        let (_, segs, nsegs, _, _, _, _, _, _) =
            unsafe { crate::root::pg_callbacks::dir_read_snap(index, 0, false, false)? };
        let mcxt = unsafe { crate::root::pg_callbacks::cur_mcxt() };
        for e in unsafe { opt_slice(segs, nsegs.max(0) as usize) } {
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
        cpg::put_fill_srf_row(fc, (c + 1) as i32, segments, f)?;
    }
    Ok(())
}
/// The stamp of a parent with the set of its keys, null when it is cheaper to probe each key. None when the parent cannot vouch for its keys.
///
/// # Safety
/// The relations are open, `snap` is a live snapshot, and `mcxt` outlives the use of the set.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn fill_connection(
    mcxt: *mut HostMemCtx,
    rows: u64,
    parent: *mut HostRel,
    pindex: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    key_att: i16,
    parent_rows: f64,
    no_horizon: bool,
) -> Result<Option<(SiftConnStampC, *mut c_void)>, SiftError> {
    let mut stamp = SiftConnStampC::default();
    let why: c_int = sift_pg_base::guard::result_out(0, |output| unsafe {
        sift_rs_conn_take(parent, pindex, snap, &mut stamp, ptr::null_mut(), output)
    })?;
    if why != SIFT_CONN_OK {
        return Ok(None);
    }
    if !no_horizon {
        cpg::set_stamp_horizon(&mut stamp, unsafe { insert_horizon(pindex)? })?;
    }
    if sift_conn_probe_cheaper(rows, parent_rows) {
        return Ok(Some((stamp, ptr::null_mut())));
    }
    let keys = unsafe { sift_rs_conn_keyset_load(mcxt, parent.cast(), key_att, snap, sift_fill_list_limit()) }?;
    Ok(Some((stamp, keys)))
}
pub(crate) fn finished_stamp(mut st: SiftConnStampC, orphans: bool) -> SiftConnStampC {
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
    let (index_r, xmin) = unsafe { (&*index, (*stamp).xmin) };
    let since = with_directory(index_r, |segments, _| {
        segments.iter().map(|segment| cpg::track_segment_inserted(index_r, segment, xmin)).sum()
    })?;
    unsafe { *out_rows = since };
    Ok(())
}
