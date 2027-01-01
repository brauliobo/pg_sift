use crate::abi::bm::SiftConnStampC;
use crate::abi::consts::SIFT_COL_MAX_COLS;
use crate::conn::decl::sift_conn_specs_free;
use crate::conn::fill_found::{sift_conn_probe_cheaper, sift_fill_list_limit};
use crate::conn::keys_probe::sift_rs_conn_keyset_load;
use crate::conn::{SIFT_CONN_OK, SIFT_CONN_STAMP_CLEAN, sift_rs_conn_take};
use crate::consts::{SIFT_CONN_MAX_CONNECTIONS, SIFT_SEG_UNIT};
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::table::col::api::SiftColDef;
use core::ffi::{CStr, c_int};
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
use crate::conn::pg::io::{conn_specs, conn_text_impl};
use crate::conn::pg::walk::sift_r3_conn_wbuf_rows;
pub(crate) fn sift_rs_conn_lifecycle(heap: &HostRel, index: &HostRel, start: bool) -> Result<(), SiftError> {
    let Some(specs) = conn_specs(index)? else { return if start { Ok(()) } else { cpg::drop_parents(index, &[]) } };
    let (tables, indexes) = cpg::parent_relations(heap, index, specs)?;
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
pub(crate) fn alter_connections(index: &HostRel) -> Result<(), SiftError> {
    let heap = cpg::open_table_of(index)?;
    sift_rs_conn_lifecycle(&heap, index, false)?;
    sift_rs_conn_lifecycle(&heap, index, true)
}
pub(crate) fn sift_rs_conn_leaves(
    index: &HostRel,
    defs: &mut [core::mem::MaybeUninit<SiftColDef>],
    mut n: c_int,
    found: &mut [core::mem::MaybeUninit<c_int>],
) -> Result<(c_int, c_int), SiftError> {
    let Some(specs) = conn_specs(index)? else { return Ok((n, 0)) };
    let sn = specs.n;
    let lim = defs.len().min(SIFT_COL_MAX_COLS as usize) as i32;
    if n + sn > lim {
        return Err(SiftError::limit(
            format!("an index with connections holds at most {lim} columns"),
            "Leave out the columns the queries do not read, or create several indexes.",
        ));
    }
    for ci in 0..(sn.max(0) as usize) {
        let sp = unsafe { &*specs.c[ci] };
        let fk_cs = if sp.fk.is_null() { c"" } else { unsafe { CStr::from_ptr(sp.fk) } };
        let fk = cpg::check_index(index, fk_cs)?;
        if fk == 0 {
            let fks = fk_cs.to_str().unwrap_or("");
            return Err(SiftError::host_sqlstate(
                SQLSTATE_UNDEFINED_COLUMN,
                format!("connect: \"{fks}\" is not a column of this index"),
            )
            .with_hint("Name the column of the index that holds the key of the parent table."));
        }
        let cf = crate::root::pg_callbacks::cstr_of(&format!("{}#found", fk_cs.to_str().unwrap_or("")));
        let path = unsafe { crate::root::pg_callbacks::pstrdup(cf.as_ptr())? };
        found[ci].write(n);
        defs[n as usize].write(SiftColDef {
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
        });
        n += 1;
    }
    unsafe { sift_conn_specs_free(specs) };
    Ok((n, sn))
}
pub(crate) fn sift_rs_conn_find(
    heap: &HostRel,
    index: &HostRel,
    fk: i16,
    parent_relid: u32,
    parent_key: i16,
) -> Result<Option<(i32, u32)>, SiftError> {
    let Some(specs) = conn_specs(index)? else { return Ok(None) };
    let sn = specs.n as usize;
    for ci in 0..sn {
        let sp = unsafe { &*specs.c[ci] };
        if let Some((_, pidx)) = cpg::connection_keys(heap, index, sp, fk, parent_relid, parent_key)? {
            return Ok(Some((if pidx == 0 { -1 } else { ci as i32 }, pidx)));
        }
    }
    Ok(None)
}
pub(crate) fn sift_rs_conn_auto(heap: &HostRel, index: &HostRel) -> Result<(), SiftError> {
    let mut used = Vec::new();
    let mut text = String::new();
    for fk in cpg::parent_info(heap, index)? {
        if used.len() == SIFT_CONN_MAX_CONNECTIONS {
            break;
        }
        let one = cpg::inspect_foreign_key(heap, index, fk)?;
        if used.contains(&one.fkatt) {
            continue;
        }
        match one.spec {
            Err(reason) => cpg::log_connection(index, &one.conname, reason, one.say)?,
            Ok(spec) => {
                if !used.is_empty() {
                    text.push_str("; ")
                }
                used.push(one.fkatt);
                text.push_str(&conn_text_impl(&spec)?);
                cpg::explain_connection(index, &one.conname, &spec)?;
            }
        }
    }
    if !used.is_empty() {
        let full = CString::new(format!("auto: {text}")).unwrap_or_default();
        cpg::set_connect_option(index, &full)?;
    }
    Ok(())
}
pub fn sift_rs_conn_enable(heap: &HostRel, index: &HostRel, read_after: bool, tag_att: i16) -> Result<u64, SiftError> {
    let (has_children, tag_ok) = cpg::check_key_for_enable(heap, index, tag_att)?;
    if has_children {
        let (cgen, ok) = crate::conn::sift_rs_conn_gen(index)?;
        if ok && tag_ok {
            return Ok(cgen.lineage);
        }
    }
    cpg::create_journal(heap, index, read_after, tag_att)
}
/// The number of rows that were ever inserted into `index`, modulo 2^32.
pub(crate) fn insert_horizon(index: &HostRel) -> Result<u32, SiftError> {
    let dir = cpg::directory_snapshot(index)?;
    dir.columns().iter().try_fold(dir.header().meta_u32(700), |horizon, segment| {
        let buffered = sift_r3_conn_wbuf_rows(index, segment)?;
        Ok(horizon.wrapping_add(buffered.unwrap_or(0) as u32))
    })
}
pub(crate) fn sift_rs_conn_fill_srf(index: &HostRel, fc: &sift_abi::HostCallInfo) -> Result<(), SiftError> {
    cpg::init_fill_srf(fc)?;
    let nspecs = conn_specs(index)?.map_or(0, |s| s.n as usize);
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
            let seg = unsafe { cseg_open_impl(index, e, sift_pg_base::pg::context(mcxt))? };
            segments += 1;
            let sn = (seg.nconn.max(0) as usize).min(nspecs);
            for c in 0..sn {
                if seg.conn[c].lineage != 0 {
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
pub(crate) unsafe fn fill_connection<'a>(
    mcxt: &'a HostMemCtx,
    rows: u64,
    parent: &HostRel,
    pindex: &HostRel,
    snap: Option<&sift_abi::HostSnap>,
    key_att: i16,
    parent_rows: f64,
    no_horizon: bool,
) -> Result<Option<(SiftConnStampC, Option<&'a sift_f1_store::conn_keys_probe_records::KeySet>)>, SiftError> {
    let mut stamp = SiftConnStampC::default();
    let why = unsafe { sift_rs_conn_take(parent, pindex, snap, &mut stamp)? };
    if why != SIFT_CONN_OK {
        return Ok(None);
    }
    if !no_horizon {
        cpg::set_stamp_horizon(&mut stamp, insert_horizon(unsafe { &*pindex.as_ptr() })?)?;
    }
    if sift_conn_probe_cheaper(rows, parent_rows) {
        return Ok(Some((stamp, None)));
    }
    let keys = unsafe { sift_rs_conn_keyset_load(mcxt, parent, key_att, snap, sift_fill_list_limit()) }?;
    Ok(Some((stamp, keys)))
}
pub(crate) fn finished_stamp(mut st: SiftConnStampC, orphans: bool) -> SiftConnStampC {
    if st.lineage != 0 && !orphans {
        st.reserved |= SIFT_CONN_STAMP_CLEAN;
    }
    st
}
pub fn sift_rs_conn_inserted_rows(index: &HostRel, stamp: &SiftConnStampC) -> Result<u64, SiftError> {
    cpg::directory_snapshot(index)?
        .columns()
        .iter()
        .map(|segment| cpg::track_segment_inserted(index, segment, stamp.xmin))
        .sum()
}
