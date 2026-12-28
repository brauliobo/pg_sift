use crate::common::SIFT_CONN_OK;
use crate::common::{
    INVALID_OID, TABLE_ERR_FEATURE_NOT_SUPPORTED, TABLE_ERR_UNDEFINED_COLUMN,
    TABLE_ERR_UNDEFINED_OBJECT, cstr_str, raise_pg_err,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
pub use sift_abi::ffi::CSiftConnStamp;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_col_am::dispatch::{FormatMajor, SIFT_FORMAT1_MAJOR, SIFT_FORMAT2_MAJOR_ID};
use sift_col_am::route::{
    JrnlCoversRowsArgs, ParentIndexCandidate, jrnl_covers_rows, parse_repack_index_oid,
    scope_journal_read_stamp, select_serving_index, xid_precedes,
};
use sift_col_api::{ConnStamp, HostAttrNum, HostRelId};
use sift_pg_base::host_result;
pub use sift_pg_col::host::types::{
    CJrnlCoversInfo, CServingCandInfo, CSiftConnParent, CSiftConnSpec, CSiftConnSpecs,
};
#[inline]
unsafe fn sift_conn_specs_free(specs: *mut CSiftConnSpecs) {
    unsafe { crate::host::sift_conn_specs_free(specs.cast()) }
}
use sift_pg_col::am::connection_journal::{
    SiftR3ConnJrnlChangedTryArgs, sift_r3_conn_collect_serving_cands_try,
    sift_r3_conn_format_major_try, sift_r3_conn_journal_alter_try, sift_r3_conn_jrnl_changed_try,
    sift_r3_conn_jrnl_covers_info_try, sift_r3_conn_jrnl_inserted_rows_try,
    sift_r3_conn_jrnl_on_try, sift_r3_conn_jrnl_take_try, sift_r3_conn_jrnl_unchanged_try,
    sift_r3_conn_jrnl_vouches_try, sift_r3_conn_major_of_try, sift_r3_conn_rel_is_f1_index_try,
    sift_r3_conn_rel_name_try, sift_r3_conn_resolve_parent_rel_try,
    sift_r3_conn_route_format1_precheck_try, sift_r3_conn_snap_xmin, sift_r3_conn_specs_try,
    sift_r3_conn_table_close_nolock_try,
};
pub unsafe fn sift_col_repack_index_oid(name: *const c_char) -> u32 {
    if name.is_null() {
        return INVALID_OID;
    }
    parse_repack_index_oid(unsafe { cstr_str(name) }).map_or(INVALID_OID, |id| id.0)
}
#[inline]
fn read_stamp(stamp: CSiftConnStamp, snap_xmin: u32) -> CSiftConnStamp {
    let mut from = stamp;
    if xid_precedes(snap_xmin, from.xmin) {
        from.xmin = snap_xmin;
    }
    from
}
pub unsafe fn sift_rs_jrnl_on(
    index: *mut HostRel,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let on = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_conn_jrnl_on_try(index, output, eb)
        })?;
        *out = on;
        Ok(())
    }
}
pub unsafe fn sift_rs_jrnl_covers_rows(
    heap: *mut HostRel,
    index: *mut HostRel,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let info = sift_pg_base::guard::host_out(CJrnlCoversInfo::default(), |output, eb| {
            sift_r3_conn_jrnl_covers_info_try(heap, index, output, eb)
        })?;
        let fmt = if info.format_major == SIFT_FORMAT2_MAJOR_ID {
            FormatMajor::F2
        } else {
            FormatMajor::F1
        };
        let covers = jrnl_covers_rows(JrnlCoversRowsArgs {
            is_sift_col: info.index_ready,
            is_ready: info.indisvalid,
            is_valid: info.indislive,
            is_live: info.is_col_index,
            is_partial: info.is_partial,
            journal_on: info.jrnl_on,
            major: fmt,
            tracks_ctid: info.track_ctid,
            key_att_not_null_validated: info.key_not_null_validated,
        });
        *out = covers;
        Ok(())
    }
}
pub unsafe fn sift_rs_jrnl_take(
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    stamp: *mut CSiftConnStamp,
    out_why: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let why = sift_pg_base::guard::host_out(SIFT_CONN_OK, |output, eb| {
            sift_r3_conn_jrnl_take_try(heap, index, snap, stamp.cast(), output, eb)
        })?;
        *out_why = why;
        Ok(())
    }
}
pub unsafe fn sift_rs_jrnl_vouches(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const CSiftConnStamp,
    snap: *mut sift_abi::HostSnap,
    out_why: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let why = sift_pg_base::guard::host_out(SIFT_CONN_OK, |output, eb| {
            sift_r3_conn_jrnl_vouches_try(heap, index, stamp.cast(), snap, output, eb)
        })?;
        *out_why = why;
        Ok(())
    }
}
pub unsafe fn sift_rs_scope_journal_read_stamp(
    rel: *mut HostRel,
    stamp: *const CSiftConnStamp,
    snap: *mut sift_abi::HostSnap,
    out: *mut CSiftConnStamp,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let is_f1_index = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_conn_rel_is_f1_index_try(rel, output, eb)
        })?;
        let s = *stamp;
        let xmin = sift_r3_conn_snap_xmin(snap);
        let res = scope_journal_read_stamp(
            is_f1_index,
            if is_f1_index {
                FormatMajor::F1
            } else {
                FormatMajor::F2
            },
            ConnStamp {
                lineage: s.lineage,
                xmin: s.xmin,
                reserved: s.reserved,
            },
            xmin,
        );
        *out = CSiftConnStamp {
            lineage: res.lineage,
            xmin: res.xmin,
            reserved: res.reserved,
        };
        Ok(())
    }
}
pub unsafe fn sift_rs_jrnl_inserted_rows(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const CSiftConnStamp,
    snap: *mut sift_abi::HostSnap,
    out_rows: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let from = read_stamp(*stamp, sift_r3_conn_snap_xmin(snap));
        let rows = sift_pg_base::guard::host_out(0u64, |output, eb| {
            sift_r3_conn_jrnl_inserted_rows_try(
                heap,
                index,
                core::ptr::from_ref(&from).cast(),
                output,
                eb,
            )
        })?;
        *out_rows = rows;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsJrnlChangedArgs {
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub stamp: *const CSiftConnStamp,
    pub snap: *mut sift_abi::HostSnap,
    pub cap: u32,
    pub heap_rows: bool,
    pub out_keys: *mut c_void,
    pub out_why: *mut c_int,
}
pub unsafe fn sift_rs_jrnl_changed(
    SiftRsJrnlChangedArgs {
        heap,
        index,
        stamp,
        snap,
        cap,
        heap_rows,
        out_keys,
        out_why,
    }: SiftRsJrnlChangedArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let why = sift_pg_base::guard::host_out(SIFT_CONN_OK, |output, eb| {
            sift_r3_conn_jrnl_changed_try(SiftR3ConnJrnlChangedTryArgs {
                heap,
                index,
                stamp: stamp.cast(),
                snap,
                cap,
                heap_rows,
                out_keys,
                out_why: output,
                err: eb,
            })
        })?;
        *out_why = why;
        Ok(())
    }
}
pub unsafe fn sift_rs_jrnl_unchanged(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const CSiftConnStamp,
    snap: *mut sift_abi::HostSnap,
    out_ok: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if stamp.is_null() {
            *out_ok = true;
            return Ok(());
        }
        let ok = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_conn_jrnl_unchanged_try(heap, index, stamp.cast(), snap, output, eb)
        })?;
        *out_ok = ok;
        Ok(())
    }
}
fn serving_index_impl(
    parent: *mut c_void,
    key: i16,
    want_major: u16,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let mut raw = ptr::null_mut();
        let n: c_int = sift_pg_base::guard::host_out(0, |output, eb| {
            sift_r3_conn_collect_serving_cands_try(parent.cast(), key, &mut raw, output, eb)
        })?;
        let mut cands: Vec<ParentIndexCandidate> = Vec::new();
        if !raw.is_null() && n > 0 {
            let slice = core::slice::from_raw_parts(raw, n as usize);
            for c in slice {
                let Ok(fmt) = FormatMajor::from_u16(c.in_service_major) else {
                    continue;
                };
                let rk = cstr_str(c.track_changes).to_owned();
                let auto_or_off = rk == "auto" || rk == "ctid" || rk == "off";
                let f2_ok = if fmt == FormatMajor::F2 {
                    if auto_or_off {
                        c.f2_jid_uninspected_ok && c.f2_jid_inspected_ok
                    } else {
                        c.f2_jid_inspected_ok
                    }
                } else if auto_or_off {
                    c.f2_jid_uninspected_ok
                } else {
                    true
                };
                if fmt == FormatMajor::F2 && !auto_or_off && !c.f2_jid_inspected_ok {
                    continue;
                }
                cands.push(ParentIndexCandidate {
                    index_oid: HostRelId(c.index_oid),
                    format_major: fmt,
                    is_sift_col: c.is_sift_col,
                    is_ready: c.is_ready,
                    is_valid: c.is_valid,
                    is_quarantined: c.is_quarantined,
                    track_changes: rk,
                    tracked_heap_attno: if c.tracks_key {
                        Some(HostAttrNum(key))
                    } else {
                        None
                    },
                    covers_key_column: c.covers_key_col,
                    parent_track_deaf: c.parent_track_deaf,
                    f2_journal_id_ok: f2_ok,
                    accepts_auto_key: c.accepts_auto_key,
                });
            }
            sift_cpg_pfree(raw.cast());
        }
        let want = if want_major == 0 {
            None
        } else {
            FormatMajor::from_u16(want_major).ok()
        };
        Ok(select_serving_index(&cands, HostAttrNum(key), want)
            .map_or(INVALID_OID, |(oid, _)| oid.0))
    }
}
pub unsafe fn sift_rs_conn_serving_index(
    parent: *mut sift_abi::HostRel,
    key: i16,
    want_major: u16,
    out_oid: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let oid = serving_index_impl(parent.cast(), key, want_major)?;
                *out_oid = oid;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
fn serving_parent_impl(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CSiftConnSpec,
    parent_out: *mut *mut c_void,
    key_out: &mut i16,
    want_major: u16,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let err_kind: c_int = sift_pg_base::guard::host_out(0, |output, eb| {
            sift_r3_conn_resolve_parent_rel_try(
                heap,
                index,
                &*spec,
                parent_out.cast(),
                key_out,
                output,
                eb,
            )
        })?;
        let s = &*spec;
        let (fk, ptable, pkey) = (
            cstr_str(s.fk),
            cstr_str(s.parent_table),
            cstr_str(s.parent_key),
        );
        match err_kind {
            1 => {
                return Err(raise_pg_err(
                    TABLE_ERR_UNDEFINED_COLUMN,
                    &format!("connect: \"{fk}\" is not a column of this index"),
                    None,
                    Some("Name the column of the index that holds the key of the parent table."),
                ));
            }
            2 => {
                return Err(raise_pg_err(
                    TABLE_ERR_FEATURE_NOT_SUPPORTED,
                    &format!("connect: column \"{fk}\" is not an integer"),
                    None,
                    Some("The key of a connection is an int2, int4 or int8 column."),
                ));
            }
            3 => {
                return Err(raise_pg_err(
                    TABLE_ERR_FEATURE_NOT_SUPPORTED,
                    "connect: the parent table is the table of the index",
                    None,
                    Some("Name the table that this table joins."),
                ));
            }
            4 => {
                return Err(raise_pg_err(
                    TABLE_ERR_FEATURE_NOT_SUPPORTED,
                    &format!("connect: \"{ptable}\" is not a heap table"),
                    None,
                    Some("The parent is a plain heap table."),
                ));
            }
            5 => {
                return Err(raise_pg_err(
                    TABLE_ERR_UNDEFINED_COLUMN,
                    &format!("connect: table \"{ptable}\" has no column \"{pkey}\""),
                    None,
                    None,
                ));
            }
            _ => {}
        }
        let (parent, key) = (*parent_out, *key_out);
        serving_index_impl(parent, key, want_major)
    }
}
fn route_parent_impl(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CSiftConnSpec,
    parent_out: &mut *mut c_void,
    want_major: u16,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let mut key = 0i16;
        let pidx = serving_parent_impl(heap, index, spec, parent_out, &mut key, want_major)?;
        if pidx != INVALID_OID {
            return Ok(pidx);
        }
        let parent = *parent_out;
        fn fetch_rel_name_and_major(oid: u32) -> Result<(String, u16), sift_host::SiftError> {
            unsafe {
                let mut maj = 0u16;
                let rname = sift_pg_base::guard::host_out(ptr::null_mut(), |rname, eb| {
                    sift_r3_conn_rel_name_try(oid, rname, eb)
                })?;
                host_result!(sift_r3_conn_major_of_try(oid, &mut maj))?;
                Ok((cstr_str(rname).to_owned(), maj))
            }
        }
        if want_major != 0 {
            let other = serving_index_impl(parent, key, 0)?;
            if other != INVALID_OID {
                let (pname, maj) = fetch_rel_name_and_major(other)?;
                return Err(raise_pg_err(
                    TABLE_ERR_FEATURE_NOT_SUPPORTED,
                    &format!(
                        "connect: index \"{pname}\" is in format major {maj}, and the index that connects to it is built in format major {want_major}"
                    ),
                    None,
                    Some(
                        "REINDEX the parent index, then this one: a connection joins two indexes of one format.",
                    ),
                ));
            }
        }
        let s = &*spec;
        let (ptable, pkey) = (cstr_str(s.parent_table), cstr_str(s.parent_key));
        Err(raise_pg_err(
            TABLE_ERR_UNDEFINED_OBJECT,
            &format!("connect: table \"{ptable}\" has no sift_col index that tracks \"{pkey}\""),
            None,
            Some(&format!(
                "CREATE INDEX .. ON {ptable} USING sift_col ({pkey}, ...) with track_changes naming {pkey} (the default for a primary key)."
            )),
        ))
    }
}
pub unsafe fn sift_rs_conn_parents(
    heap: *mut HostRel,
    index: *mut HostRel,
    specs: *const CSiftConnSpecs,
    out: *mut CSiftConnParent,
    out_n: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if specs.is_null() {
            *out_n = 0;
            return Ok(());
        }
        let major = sift_pg_base::guard::host_out(0u16, |output, eb| {
            sift_r3_conn_format_major_try(index, output, eb)
        })?;
        let sp = &*specs;
        let count = (sp.n.max(0) as usize).min(8);
        let mut refs: Vec<CSiftConnParent> = Vec::with_capacity(count);
        for spec_ptr in &sp.c[..count] {
            let mut parent = ptr::null_mut();
            let pidx = route_parent_impl(heap, index, *spec_ptr, &mut parent, major)?;
            let table_oid = sift_cpg_rel_oid(parent.cast());
            sift_r3_conn_table_close_nolock_try(parent.cast());
            if !refs.iter().any(|r| r.index == pidx) {
                refs.push(CSiftConnParent {
                    table: table_oid,
                    index: pidx,
                    spec: *spec_ptr,
                });
            }
        }
        sift_host::sort::sort_by(&mut refs[..], &mut |a, b| {
            a.table.cmp(&b.table).then_with(|| a.index.cmp(&b.index))
        });
        for (i, item) in refs.iter().enumerate() {
            *out.add(i) = *item;
        }
        *out_n = refs.len() as i32;
        Ok(())
    }
}
pub unsafe fn sift_rs_conn_route_serving(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CSiftConnSpec,
    parent_out: *mut *mut c_void,
    out_oid: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let major = sift_pg_base::guard::host_out(0u16, |output, eb| {
            sift_r3_conn_format_major_try(index, output, eb)
        })?;
        let mut key = 0i16;
        let pidx = serving_parent_impl(heap, index, spec, parent_out, &mut key, major)?;
        *out_oid = pidx;
        Ok(())
    }
}
fn any_parent_check(
    heap: *mut HostRel,
    index: *mut HostRel,
    want_major: u16,
    check_f1: bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let specs = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_conn_specs_try(index, output, eb)
        })?;
        if specs.is_null() {
            return Ok(false);
        }
        struct SpecsGuard(*mut CSiftConnSpecs);
        impl Drop for SpecsGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { sift_conn_specs_free(self.0) };
                }
            }
        }
        let _guard = SpecsGuard(specs);
        let sp = &*specs;
        let count = (sp.n.max(0) as usize).min(8);
        for spec_ptr in &sp.c[..count] {
            let mut parent = ptr::null_mut();
            let pidx = route_parent_impl(heap, index, *spec_ptr, &mut parent, want_major)?;
            sift_r3_conn_table_close_nolock_try(parent.cast());
            if check_f1 {
                let maj = sift_pg_base::guard::host_out(0u16, |output, eb| {
                    sift_r3_conn_major_of_try(pidx, output, eb)
                })?;
                if maj == SIFT_FORMAT1_MAJOR {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
pub unsafe fn sift_rs_conn_route_format1(
    heap: *mut HostRel,
    index: *mut HostRel,
    out_f1: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let mut f1 = sift_pg_base::guard::host_out(false, |output, eb| {
                    sift_r3_conn_route_format1_precheck_try(heap, index, output, eb)
                })?;
                if !f1 {
                    f1 = any_parent_check(heap, index, 0, true)?;
                }
                *out_f1 = f1;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe fn sift_rs_conn_route_check_parents(
    heap: *mut HostRel,
    index: *mut HostRel,
    major: u16,
) -> Result<(), sift_host::SiftError> {
    let _ = any_parent_check(heap, index, major, false)?;
    Ok(())
}
pub unsafe fn sift_rs_conn_route_alter(
    heap: *mut HostRel,
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let major = sift_pg_base::guard::host_out(0u16, |output, eb| {
                    sift_r3_conn_format_major_try(index, output, eb)
                })?;
                let _ = any_parent_check(heap, index, major, false)?;
                host_result!(sift_r3_conn_journal_alter_try(heap, index))?;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
use crate::types::{sift_cpg_pfree, sift_cpg_rel_oid};
