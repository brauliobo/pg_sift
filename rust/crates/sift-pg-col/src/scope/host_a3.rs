use super::ffi;
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, COL_FORMAT2_MAJOR, NO_LOCK, attribute_info, cm_peek_format, cm_rel_info,
    sift_cpg_get_attnum, sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_current,
    sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_name, sift_cpg_rel_oid, sift_cpg_table_close,
    sift_cpg_table_open,
};
use crate::am::tramps::sift_col_is_index;
use crate::host::agg::sift_scope_word_type;
use crate::host::f1::{sift_col_row_key_on, sift_conn_integer_type};
use crate::ks::ks_dep_scan;
use crate::leaves::access;
use crate::scope::declaration::{
    col_is_text, cstr_lossy, notice_err, raise_err, read_spec, sift_scope_max_multiplicity,
};
use crate::scope::tramps::sift_scope_is_journal;
use crate::track::swap::sift_rs_col_swap_origin;
use core::ffi::c_void;
use core::ptr;
use sift_abi::col::{
    SIFT_COLD_CODED, SIFT_COLD_SCOPE, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_INT8,
};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_core::abi::SiftColDef;
use std::format;
unsafe fn scope_spec_count(
    index: *mut sift_abi::HostRel,
    ordinal: i32,
) -> Result<(i32, *mut sift_abi::handles::SiftScopeSpec), SiftError> {
    let (mut count, mut spec) = (0, ptr::null_mut());
    unsafe { host_result!(ffi::sift_sc_spec(index, ordinal, &mut count, &mut spec))? };
    Ok((count, spec))
}
pub(super) unsafe fn resolve_precheck(
    heap: *mut sift_abi::HostRel,
    idx: *mut sift_abi::HostRel,
    sticky: bool,
) -> Result<(i64, u64, bool), SiftError> {
    unsafe {
        let (count, _) = scope_spec_count(idx, -1)?;
        let (sp_n, mut origin) = (i64::from(count), 0u32);
        if sp_n > 0 {
            origin = host_out(0u32, |o, eb| {
                sift_rs_col_swap_origin(heap.cast(), idx, false, o, eb)
            })?;
            let scope_am = host_out(0u32, |o, eb| ffi::sift_sc_am(o, eb))?;
            let iinfo = cm_rel_info(idx);
            let hinfo = cm_rel_info(heap.cast());
            let is_col = sift_col_is_index(idx);
            if iinfo.am != scope_am && (!is_col || !hinfo.plain_heap) {
                raise_err(
                    2,
                    "scope: the index must be a sift_col index on a heap table",
                    None,
                    Some("Declare a scope on a sift_col index of a heap table."),
                )?;
            }
            let mut column = ffi::ScopeColumn::default();
            host_result!(ffi::sift_sc_column(heap.cast(), 0, &mut column))?;
            if !sticky && column.partition {
                let hname = cstr_lossy(sift_cpg_rel_name(heap.cast()));
                notice_err(
                    &format!(
                        "scope: \"{hname}\" is a partition: a statement over the partitioned table reads no scope"
                    ),
                    Some(
                        "A statement on this partition reads the scope units of its index; the scope index of each partition is declared on that partition.",
                    ),
                    None,
                )?;
            }
        }
        let owner = if origin != 0 {
            origin
        } else {
            sift_cpg_rel_oid(idx)
        } as u64;
        Ok((sp_n, owner, sift_col_is_index(idx)))
    }
}
pub(super) unsafe fn sync_edges(
    rel: *mut sift_abi::HostRel,
    arg_keep: *const u32,
    arg_count: u64,
) -> Result<(), SiftError> {
    unsafe {
        let idx_oid = sift_cpg_rel_oid(rel);
        let mut keep = std::vec::Vec::new();
        for &v in sift_pg_base::guard::opt_slice(arg_keep, arg_count as usize) {
            if !keep.contains(&v) {
                keep.push(v);
            }
        }
        crate::ks::sift_ks_advance_command()?;
        let edges = ks_dep_scan(idx_oid, false, b'n', true, true)?;
        let scope_am = host_out(0u32, |o, eb| ffi::sift_sc_am(o, eb))?;
        let rinfo = cm_rel_info(rel);
        let mut present = std::vec::Vec::new();
        for edge in edges {
            let mut qk = crate::ks::KsRelation::default();
            host_result!(crate::ks::sift_ks_relation(edge, &mut qk))?;
            if !qk.found || qk.kind != b'i' {
                continue;
            }
            let is_col_e = crate::am::tramps::sift_col_is_index_oid(edge);
            let edge_heap = ffi::sift_sc_index_heap(edge, true)?;
            if is_col_e
                && (!sift_scope_is_journal(edge)
                    || (rinfo.am == scope_am && edge_heap == rinfo.heap_oid))
            {
                if sift_col_is_index(rel) {
                    let ei = host_out(ptr::null_mut(), |o, eb| {
                        sift_cpg_index_open(edge, ACCESS_SHARE_LOCK, o, eb)
                    })?;
                    let res = (|| -> Result<(), SiftError> {
                        if !sift_col_row_key_on(ei)
                            && let Ok((_, maj, _)) = cm_peek_format(ei)
                            && maj == COL_FORMAT2_MAJOR
                        {
                            let parent =
                                host_out(0u32, |o, eb| ffi::sift_sc_parent(rel, ei, o, eb))?;
                            if !keep.contains(&parent) {
                                keep.push(parent);
                            }
                        }
                        Ok(())
                    })();
                    sift_cpg_index_close(ei, ACCESS_SHARE_LOCK);
                    res?;
                }
                continue;
            }
            present.push(edge);
        }
        for (action, src, skip) in [
            (
                crate::ks::sift_ks_undepend
                    as unsafe extern "C" fn(u32, u32, u8, *mut SiftErrBuf) -> SiftStatus,
                &present,
                &keep,
            ),
            (crate::ks::sift_ks_depend, &keep, &present),
        ] {
            for &oid in src {
                if !skip.contains(&oid) {
                    host_result!(action(idx_oid, oid, b'n'))?;
                }
            }
        }
        crate::ks::sift_ks_advance_command()
    }
}
pub(super) unsafe fn record_limits(idx: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    unsafe {
        let (count, _) = scope_spec_count(idx, -1)?;
        let mut txt = std::string::String::new();
        let mut missing = false;
        for i in 0..count {
            let (_, spec_ptr) = scope_spec_count(idx, i)?;
            let sv = read_spec(spec_ptr.cast(), 0);
            if i > 0 {
                txt.push_str("; ");
            }
            txt.push_str(&cstr_lossy(sv.text));
            if sv.max_mult == 0.0 {
                let mm = sift_scope_max_multiplicity;
                txt.push_str(&format!(" max_multiplicity({mm})"));
                missing = true;
            }
        }
        if missing {
            let cs = sift_pg_base::cstr::cstring_lossy(txt);
            host_result!(ffi::sift_sc_set_option(idx, cs.as_ptr()))?;
        }
        Ok(())
    }
}
pub(super) unsafe fn alter_check_major(arg_index: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    let major = host_out(0u64, |o, eb| unsafe {
        access::sift_cm_major(arg_index.cast(), o, eb)
    })?;
    if major as u16 != COL_FORMAT2_MAJOR {
        raise_err(
            2,
            "a sift_col index of format major 1 has no scope keyed by a date or a timestamp",
            None,
            Some("REINDEX the index in format major 2, then declare the scope."),
        )?;
    }
    Ok(())
}
pub(super) unsafe fn scope_text_columns(
    arg_index: *mut sift_abi::HostRel,
    arg_ordinal: i64,
) -> Result<(bool, bool), SiftError> {
    unsafe {
        let (_, s_ptr) = scope_spec_count(arg_index, arg_ordinal as i32)?;
        Ok((
            col_is_text(arg_index, s_ptr.cast(), true)?,
            col_is_text(arg_index, s_ptr.cast(), false)?,
        ))
    }
}
pub(super) unsafe fn stamp_key_of(
    idx: *mut sift_abi::HostRel,
    arg_ordinal: i64,
) -> Result<bool, SiftError> {
    unsafe {
        let (_, s_ptr) = scope_spec_count(idx, arg_ordinal as i32)?;
        let sv = read_spec(s_ptr.cast(), 0);
        let hoid = cm_rel_info(idx).heap_oid;
        let roid = crate::common::resolve_scope_rel(hoid, sv.schema, sv.name, NO_LOCK, true)?;
        let mut ty = 0u32;
        if roid != 0 {
            let att = sift_cpg_get_attnum(roid, sv.b);
            if att != 0
                && let Ok(rel) = host_out(ptr::null_mut(), |o, eb| {
                    sift_cpg_table_open(roid, ACCESS_SHARE_LOCK, o, eb)
                })
            {
                ty = attribute_info(cm_rel_info(rel).desc, att).type_oid;
                sift_cpg_table_close(rel, ACCESS_SHARE_LOCK);
            }
        }
        Ok(sift_scope_word_type(ty) && !sift_conn_integer_type(ty))
    }
}
pub(super) unsafe fn init_scope_leaf(
    idx: *mut sift_abi::HostRel,
    defs: *mut SiftColDef,
    arg_ordinal: i64,
    arg_column: i64,
) -> Result<(), SiftError> {
    unsafe {
        let (_, s_ptr) = scope_spec_count(idx, arg_ordinal as i32)?;
        let sv = read_spec(s_ptr.cast(), 0);
        let hoid = cm_rel_info(idx).heap_oid;
        let mut ic_res: i64 = sift_cpg_get_attnum(hoid, sv.fk) as i64;
        host_result!(access::sift_cm_index_column(idx.cast(), &mut ic_res))?;
        let fk = ic_res as i16;
        if fk == 0 {
            let (kn, fks) = (cstr_lossy(sv.key_name), cstr_lossy(sv.fk));
            raise_err(
                5,
                &format!("scope \"{kn}\": \"{fks}\" is not a column of this index"),
                None,
                Some("Name the column of the index that holds the member key."),
            )?;
        }
        let coded = col_is_text(idx, s_ptr.cast(), true)? || col_is_text(idx, s_ptr.cast(), false)?;
        let kn = cstr_lossy(sv.key_name);
        let pstr = format!("{kn}#scope");
        let pbuf = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_palloc(sift_cpg_mcxt_current().cast(), pstr.len() + 1, false, o, eb)
        })?;
        sift_pg_base::guard::copy_opt(pstr.as_ptr(), pbuf.cast::<u8>(), pstr.len());
        *pbuf.cast::<u8>().add(pstr.len()) = 0;
        let n = arg_column as i32;
        defs.add(n as usize).write(SiftColDef {
            id: n as i16,
            parent: -1,
            kind: SIFT_COLK_SCALAR,
            store: SIFT_COLS_INT,
            flags: SIFT_COLD_SCOPE | if coded { SIFT_COLD_CODED } else { 0 },
            attno: fk,
            col_type: SIFT_COLT_INT8,
            path: pbuf.cast(),
            ..SiftColDef::default()
        });
        Ok(())
    }
}
pub(super) unsafe fn scope_kept_data(
    idx: *mut sift_abi::HostRel,
    arg_ordinal: i64,
) -> Result<(bool, *mut c_void, u64), SiftError> {
    unsafe {
        let (_, s_ptr) = scope_spec_count(idx, arg_ordinal as i32)?;
        let sv = read_spec(s_ptr.cast(), 0);
        if !sv.has_cols {
            return Ok((false, ptr::null_mut(), 0));
        }
        let (mut names, mut count) = (ptr::null_mut(), 0);
        host_result!(ffi::sift_sc_names(
            sv.cols_list.cast(),
            &mut names,
            &mut count
        ))?;
        let nc = count as usize;
        let res = (|| -> Result<(*mut c_void, u64), SiftError> {
            let arr_p = host_out(ptr::null_mut(), |o, eb| {
                sift_cpg_palloc(sift_cpg_mcxt_current().cast(), (nc + 1) * 2, false, o, eb)
            })?;
            let atts = arr_p.cast::<i16>();
            let iinfo = cm_rel_info(idx);
            let mut ic_res: i64 = sift_cpg_get_attnum(iinfo.heap_oid, sv.fk) as i64;
            host_result!(access::sift_cm_index_column(idx.cast(), &mut ic_res))?;
            let mut natt = 0usize;
            atts.add(natt).write(ic_res as i16);
            natt += 1;
            let natts = iinfo.natts as usize;
            for &nm in sift_pg_base::guard::opt_slice(names, nc) {
                for a in 1..=natts {
                    let aq = attribute_info(iinfo.desc, a as i16);
                    if sift_pg_base::cstr::cstr_bytes(aq.name) == sift_pg_base::cstr::cstr_bytes(nm)
                    {
                        atts.add(natt).write(a as i16);
                        natt += 1;
                        break;
                    }
                }
            }
            Ok((arr_p, natt as u64))
        })();
        if !names.is_null() {
            sift_cpg_pfree(names.cast());
        }
        let (attrs, out_count) = res?;
        Ok((true, attrs, out_count))
    }
}
pub(super) unsafe fn pairs_multiset_index(
    arg_index: *mut sift_abi::HostRel,
    arg_spec: *const sift_abi::handles::SiftScopeSpec,
) -> Result<(*mut sift_abi::HostRel, i64, i64), SiftError> {
    unsafe {
        let sv = read_spec(arg_spec.cast(), 0);
        let hoid = cm_rel_info(arg_index).heap_oid;
        let roid =
            crate::common::resolve_scope_rel(hoid, sv.schema, sv.name, ACCESS_SHARE_LOCK, false)?;
        let rel = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_table_open(roid, ACCESS_SHARE_LOCK, o, eb)
        })?;
        Ok((
            rel.cast(),
            sift_cpg_get_attnum(roid, sv.a) as i64,
            sift_cpg_get_attnum(roid, sv.b) as i64,
        ))
    }
}
pub(super) unsafe fn check_dup_hop_err(
    arg_spec: *const sift_abi::handles::SiftScopeSpec,
    arg_hop: i64,
) -> Result<(), SiftError> {
    unsafe {
        let sv = read_spec(arg_spec.cast(), arg_hop);
        let (kn, rn, ra, rb) = (
            cstr_lossy(sv.key_name),
            cstr_lossy(sv.name),
            cstr_lossy(sv.a),
            cstr_lossy(sv.b),
        );
        raise_err(
            2,
            &format!("scope \"{kn}\": the declaration reads \"{rn}\" ({ra}, {rb}) twice"),
            None,
            Some(
                "The direct pairs, the pairs by the via column and the via relation are three different sets of columns.",
            ),
        )
    }
}
pub(super) fn check_max_cols_err(arg_limit: i64) -> Result<(), SiftError> {
    raise_err(
        3,
        &format!("an index with a scope holds at most {arg_limit} columns"),
        None,
        Some("Leave out the columns the queries do not read, or create several indexes."),
    )
}
pub(super) fn btree_unique(arg_btree: u64) -> Result<bool, SiftError> {
    unsafe {
        let idx = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_index_open(arg_btree as u32, ACCESS_SHARE_LOCK, o, eb)
        })?;
        let mut out_unique = false;
        ffi::sift_sc_pair(idx, 0, 0, &mut out_unique);
        sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
        Ok(out_unique)
    }
}
