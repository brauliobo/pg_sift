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
    col_is_text, cstr_lossy, notice, raise, read_spec, sift_scope_max_multiplicity,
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
use sift_pg_base::guard::call_host;
use sift_pg_core::abi::SiftColDef;
use std::ffi::CString;
use std::format;
pub(super) unsafe fn resolve_precheck(
    arg_heap: *mut c_void,
    arg_index: *mut sift_abi::HostRel,
    arg_sticky: bool,
) -> Result<(i64, u64, bool), SiftError> {
    let (mut out_count, mut out_owner, mut out_columnar) = (0i64, 0u64, false);
    call_host(|eb| {
        let (heap, idx) = (arg_heap, arg_index);
        let (mut count, mut spec_ptr) = (0, ptr::null_mut());
        crate::try_status!(unsafe { ffi::sift_sc_spec(idx, -1, &mut count, &mut spec_ptr, eb) });
        let (sp_n, mut origin) = (i64::from(count), 0u32);
        if sp_n > 0 {
            crate::try_status!(unsafe {
                sift_rs_col_swap_origin(heap.cast(), idx, false, &mut origin, eb)
            });
            let mut scope_am = 0;
            crate::try_status!(unsafe { ffi::sift_sc_am(&mut scope_am, eb) });
            let iinfo = unsafe { cm_rel_info(idx) };
            let hinfo = unsafe { cm_rel_info(heap.cast()) };
            let is_col = unsafe { sift_col_is_index(idx) };
            if iinfo.am != scope_am && (!is_col || !hinfo.plain_heap) {
                return unsafe {
                    raise(
                        2,
                        "scope: the index must be a sift_col index on a heap table",
                        None,
                        Some("Declare a scope on a sift_col index of a heap table."),
                        eb,
                    )
                };
            }
            let mut column = ffi::ScopeColumn::default();
            crate::try_status!(unsafe { ffi::sift_sc_column(heap.cast(), 0, &mut column, eb) });
            if !arg_sticky && column.partition {
                let hname = unsafe { cstr_lossy(sift_cpg_rel_name(heap.cast())) };
                crate::try_status!(unsafe {
                    notice(
                        &format!(
                            "scope: \"{hname}\" is a partition: a statement over the partitioned table reads no scope"
                        ),
                        Some(
                            "A statement on this partition reads the scope units of its index; the scope index of each partition is declared on that partition.",
                        ),
                        None,
                        eb,
                    )
                });
            }
        }
        out_count = sp_n;
        out_owner = if origin != 0 {
            origin
        } else {
            unsafe { sift_cpg_rel_oid(idx) }
        } as u64;
        out_columnar = unsafe { sift_col_is_index(idx) };
        SiftStatus::Ok
    })?;
    Ok((out_count, out_owner, out_columnar))
}
pub(super) unsafe fn sync_edges(
    arg_index: *mut sift_abi::HostRel,
    arg_keep: *mut c_void,
    arg_count: u64,
) -> Result<(), SiftError> {
    call_host(|eb| {
        let rel = arg_index;
        let idx_oid = unsafe { sift_cpg_rel_oid(rel) };
        let karr = arg_keep.cast::<u32>();
        let mut keep = std::vec::Vec::new();
        for &v in unsafe { sift_pg_base::guard::opt_slice(karr, arg_count as usize) } {
            if !keep.contains(&v) {
                keep.push(v);
            }
        }
        crate::try_status!(unsafe { crate::ks::sift_ks_advance_command(eb) });
        let (edges, ne) = match unsafe { ks_dep_scan(idx_oid, false, b'n', true, true, eb) } {
            Ok(v) => v,
            Err(s) => return s,
        };
        let mut scope_am = 0;
        crate::try_status!(unsafe { ffi::sift_sc_am(&mut scope_am, eb) });
        let rinfo = unsafe { cm_rel_info(rel) };
        let mut present = std::vec::Vec::new();
        for i in 0..ne {
            let edge = unsafe { *edges.add(i) };
            let mut qk = crate::ks::KsRelation::default();
            crate::try_status!(unsafe { crate::ks::sift_ks_relation(edge, &mut qk, eb) });
            if !qk.found || qk.kind != b'i' {
                continue;
            }
            let is_col_e = unsafe { crate::am::tramps::sift_col_is_index_oid(edge) };
            let mut edge_heap = 0;
            crate::try_status!(unsafe { ffi::sift_sc_index_heap(edge, true, &mut edge_heap, eb) });
            if is_col_e
                && (!unsafe { sift_scope_is_journal(edge) }
                    || (rinfo.am == scope_am && edge_heap == rinfo.heap_oid))
            {
                if unsafe { sift_col_is_index(rel) } {
                    let mut ei = ptr::null_mut();
                    let st = unsafe { sift_cpg_index_open(edge, ACCESS_SHARE_LOCK, &mut ei, eb) };
                    if st != SiftStatus::Ok {
                        unsafe { sift_cpg_pfree(edges.cast()) };
                        return st;
                    }
                    if !unsafe { sift_col_row_key_on(ei) } {
                        if let Ok((_, maj, _)) = unsafe { cm_peek_format(ei, eb) } {
                            if maj == COL_FORMAT2_MAJOR {
                                let mut parent = 0;
                                let st = unsafe { ffi::sift_sc_parent(rel, ei, &mut parent, eb) };
                                if st != SiftStatus::Ok {
                                    unsafe {
                                        sift_cpg_index_close(ei, ACCESS_SHARE_LOCK);
                                        sift_cpg_pfree(edges.cast())
                                    };
                                    return st;
                                }
                                let uo = parent;
                                if !keep.contains(&uo) {
                                    keep.push(uo);
                                }
                            }
                        }
                    }
                    unsafe { sift_cpg_index_close(ei, ACCESS_SHARE_LOCK) };
                }
                continue;
            }
            present.push(edge);
        }
        if !edges.is_null() {
            unsafe { sift_cpg_pfree(edges.cast()) };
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
                    crate::try_status!(unsafe { action(idx_oid, oid, b'n', eb) });
                }
            }
        }
        unsafe { crate::ks::sift_ks_advance_command(eb) }
    })
}
pub(super) unsafe fn record_limits(arg_index: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    call_host(|eb| {
        let idx = arg_index;
        let mut count = 0;
        let mut spec_ptr = ptr::null_mut();
        crate::try_status!(unsafe { ffi::sift_sc_spec(idx, -1, &mut count, &mut spec_ptr, eb) });
        let n = i64::from(count);
        let mut txt = std::string::String::new();
        let mut missing = false;
        for i in 0..n {
            crate::try_status!(unsafe {
                ffi::sift_sc_spec(idx, i as i32, &mut count, &mut spec_ptr, eb)
            });
            let sv = unsafe { read_spec(spec_ptr.cast(), 0) };
            if i > 0 {
                txt.push_str("; ");
            }
            txt.push_str(&unsafe { cstr_lossy(sv.text) });
            if sv.max_mult == 0.0 {
                let mm = unsafe { sift_scope_max_multiplicity };
                txt.push_str(&format!(" max_multiplicity({mm})"));
                missing = true;
            }
        }
        if missing {
            let cs = CString::new(txt).unwrap();
            return unsafe { ffi::sift_sc_set_option(idx, cs.as_ptr(), eb) };
        }
        SiftStatus::Ok
    })
}
pub(super) unsafe fn alter_check_major(arg_index: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    call_host(|eb| {
        let mut mc_res = 0u64;
        crate::try_status!(unsafe { access::sift_cm_major(arg_index.cast(), &mut mc_res, eb) });
        if mc_res as u16 != COL_FORMAT2_MAJOR {
            return unsafe {
                raise(
                    2,
                    "a sift_col index of format major 1 has no scope keyed by a date or a timestamp",
                    None,
                    Some("REINDEX the index in format major 2, then declare the scope."),
                    eb,
                )
            };
        }
        SiftStatus::Ok
    })
}
unsafe fn scope_spec(
    index: *mut sift_abi::HostRel,
    ordinal: i64,
    eb: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut spec = ptr::null_mut();
    // SAFETY: caller passes valid index relation.
    let status = unsafe { ffi::sift_sc_spec(index, ordinal as i32, &mut 0, &mut spec, eb) };
    if status == SiftStatus::Ok {
        Ok(spec.cast())
    } else {
        Err(status)
    }
}
pub(super) unsafe fn scope_text_columns(
    arg_index: *mut sift_abi::HostRel,
    arg_ordinal: i64,
) -> Result<(bool, bool), SiftError> {
    let (mut key_text, mut member_text) = (false, false);
    call_host(|eb| {
        let s_ptr = match unsafe { scope_spec(arg_index, arg_ordinal, eb) } {
            Ok(spec) => spec,
            Err(st) => return st,
        };
        key_text = match unsafe { col_is_text(arg_index, s_ptr.cast(), true, eb) } {
            Ok(v) => v,
            Err(s) => return s,
        };
        member_text = match unsafe { col_is_text(arg_index, s_ptr.cast(), false, eb) } {
            Ok(v) => v,
            Err(s) => return s,
        };
        SiftStatus::Ok
    })?;
    Ok((key_text, member_text))
}
pub(super) unsafe fn stamp_key_of(
    arg_index: *mut sift_abi::HostRel,
    arg_ordinal: i64,
) -> Result<bool, SiftError> {
    let mut out_stamp = false;
    call_host(|eb| unsafe {
        let idx = arg_index;
        let s_ptr = sift_pg_base::try_status!(value, scope_spec(idx, arg_ordinal, eb));
        let sv = read_spec(s_ptr.cast(), 0);
        let hoid = cm_rel_info(idx).heap_oid;
        let roid =
            match crate::common::resolve_scope_rel(hoid, sv.schema, sv.name, NO_LOCK, true, eb) {
                Ok(v) => v,
                Err(st) => return st,
            };
        let mut ty = 0u32;
        if roid != 0 {
            let att = sift_cpg_get_attnum(roid, sv.b);
            if att != 0 {
                let mut rel = ptr::null_mut();
                if sift_cpg_table_open(roid, ACCESS_SHARE_LOCK, &mut rel, eb) == SiftStatus::Ok {
                    let aq = attribute_info(cm_rel_info(rel).desc, att);
                    ty = aq.type_oid;
                    sift_cpg_table_close(rel, ACCESS_SHARE_LOCK);
                }
            }
        }
        out_stamp = sift_scope_word_type(ty) && !sift_conn_integer_type(ty);
        SiftStatus::Ok
    })?;
    Ok(out_stamp)
}
pub(super) unsafe fn init_scope_leaf(
    arg_index: *mut sift_abi::HostRel,
    arg_defs: *mut SiftColDef,
    arg_ordinal: i64,
    arg_column: i64,
) -> Result<(), SiftError> {
    call_host(|eb| unsafe {
        let idx = arg_index;
        let defs = arg_defs.cast::<SiftColDef>();
        let s_ptr = sift_pg_base::try_status!(value, scope_spec(idx, arg_ordinal, eb));
        let sv = read_spec(s_ptr.cast(), 0);
        let hoid = cm_rel_info(idx).heap_oid;
        let hat = sift_cpg_get_attnum(hoid, sv.fk);
        let mut ic_res: i64 = hat as i64;
        crate::try_status!(access::sift_cm_index_column(idx.cast(), &mut ic_res, eb));
        let fk = ic_res as i16;
        if fk == 0 {
            let (kn, fks) = (cstr_lossy(sv.key_name), cstr_lossy(sv.fk));
            return raise(
                5,
                &format!("scope \"{kn}\": \"{fks}\" is not a column of this index"),
                None,
                Some("Name the column of the index that holds the member key."),
                eb,
            );
        }
        let coded = match (
            col_is_text(idx, s_ptr.cast(), true, eb),
            col_is_text(idx, s_ptr.cast(), false, eb),
        ) {
            (Ok(a), Ok(b)) => a || b,
            (Err(s), _) | (_, Err(s)) => return s,
        };
        let kn = cstr_lossy(sv.key_name);
        let pstr = format!("{kn}#scope");
        let mut pbuf = ptr::null_mut();
        crate::try_status!(sift_cpg_palloc(
            sift_cpg_mcxt_current().cast(),
            pstr.len() + 1,
            false,
            &mut pbuf,
            eb,
        ));
        ptr::copy_nonoverlapping(pstr.as_ptr(), pbuf.cast::<u8>(), pstr.len());
        *pbuf.cast::<u8>().add(pstr.len()) = 0;
        let n = arg_column as i32;
        let mut d = SiftColDef::default();
        d.id = n as i16;
        d.parent = -1;
        d.kind = SIFT_COLK_SCALAR;
        d.store = SIFT_COLS_INT;
        d.flags = SIFT_COLD_SCOPE | if coded { SIFT_COLD_CODED } else { 0 };
        d.attno = fk;
        d.col_type = SIFT_COLT_INT8;
        d.path = pbuf.cast();
        *defs.add(n as usize) = d;
        SiftStatus::Ok
    })
}
pub(super) unsafe fn scope_kept_data(
    arg_index: *mut sift_abi::HostRel,
    arg_ordinal: i64,
) -> Result<(bool, *mut c_void, u64), SiftError> {
    let (mut has_cols, mut attrs, mut out_count) = (false, ptr::null_mut(), 0u64);
    call_host(|eb| unsafe {
        let idx = arg_index;
        let s_ptr = sift_pg_base::try_status!(value, scope_spec(idx, arg_ordinal, eb));
        let sv = read_spec(s_ptr.cast(), 0);
        has_cols = sv.has_cols;
        if sv.has_cols {
            let mut names = ptr::null_mut();
            let mut count = 0;
            crate::try_status!(ffi::sift_sc_names(
                sv.cols_list.cast(),
                &mut names,
                &mut count,
                eb
            ));
            let nc = count as usize;
            let mut arr_p = ptr::null_mut();
            let st = sift_cpg_palloc(
                sift_cpg_mcxt_current().cast(),
                (nc + 1) * 2,
                false,
                &mut arr_p,
                eb,
            );
            if st != SiftStatus::Ok {
                if !names.is_null() {
                    sift_cpg_pfree(names.cast());
                }
                return st;
            }
            let atts = arr_p.cast::<i16>();
            let iinfo = cm_rel_info(idx);
            let hat = sift_cpg_get_attnum(iinfo.heap_oid, sv.fk);
            let mut ic_res: i64 = hat as i64;
            crate::try_status!(access::sift_cm_index_column(idx.cast(), &mut ic_res, eb));
            let mut natt = 0usize;
            *atts.add(natt) = ic_res as i16;
            natt += 1;
            let natts = iinfo.natts as usize;
            for &nm in sift_pg_base::guard::opt_slice(names, nc) {
                for a in 1..=natts {
                    let aq = attribute_info(iinfo.desc, a as i16);
                    if core::ffi::CStr::from_ptr(aq.name).to_bytes()
                        == core::ffi::CStr::from_ptr(nm).to_bytes()
                    {
                        *atts.add(natt) = a as i16;
                        natt += 1;
                        break;
                    }
                }
            }
            if !names.is_null() {
                sift_cpg_pfree(names.cast());
            }
            attrs = arr_p;
            out_count = natt as u64;
        }
        SiftStatus::Ok
    })?;
    Ok((has_cols, attrs, out_count))
}
pub(super) unsafe fn pairs_multiset_index(
    arg_index: *mut sift_abi::HostRel,
    arg_spec: *mut c_void,
) -> Result<(*mut c_void, i64, i64), SiftError> {
    let (mut relation, mut member, mut key) = (ptr::null_mut(), 0i64, 0i64);
    call_host(|eb| {
        let sv = unsafe { read_spec(arg_spec.cast(), 0) };
        let hoid = unsafe { cm_rel_info(arg_index) }.heap_oid;
        let roid = match unsafe {
            crate::common::resolve_scope_rel(hoid, sv.schema, sv.name, ACCESS_SHARE_LOCK, false, eb)
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut rel = ptr::null_mut();
        let st = unsafe { sift_cpg_table_open(roid, ACCESS_SHARE_LOCK, &mut rel, eb) };
        if st == SiftStatus::Ok {
            relation = rel.cast();
            member = unsafe { sift_cpg_get_attnum(roid, sv.a) } as i64;
            key = unsafe { sift_cpg_get_attnum(roid, sv.b) } as i64;
        }
        st
    })?;
    Ok((relation, member, key))
}
pub(super) unsafe fn check_dup_hop_err(
    arg_spec: *mut c_void,
    arg_hop: i64,
) -> Result<(), SiftError> {
    call_host(|eb| unsafe {
        let sv = read_spec(arg_spec.cast(), arg_hop);
        let (kn, rn, ra, rb) = (
            cstr_lossy(sv.key_name),
            cstr_lossy(sv.name),
            cstr_lossy(sv.a),
            cstr_lossy(sv.b),
        );
        raise(
            2,
            &format!("scope \"{kn}\": the declaration reads \"{rn}\" ({ra}, {rb}) twice"),
            None,
            Some(
                "The direct pairs, the pairs by the via column and the via relation are three different sets of columns.",
            ),
            eb,
        )
    })
}
pub(super) unsafe fn check_max_cols_err(arg_limit: i64) -> Result<(), SiftError> {
    call_host(|eb| unsafe {
        raise(
            3,
            &format!("an index with a scope holds at most {} columns", arg_limit),
            None,
            Some("Leave out the columns the queries do not read, or create several indexes."),
            eb,
        )
    })
}
pub(super) unsafe fn btree_unique(arg_btree: u64) -> Result<bool, SiftError> {
    let mut out_unique = false;
    call_host(|eb| {
        let mut idx = ptr::null_mut();
        crate::try_status!(unsafe {
            sift_cpg_index_open(arg_btree as u32, ACCESS_SHARE_LOCK, &mut idx, eb)
        });
        unsafe {
            ffi::sift_sc_pair(idx, 0, 0, &mut out_unique);
            sift_cpg_index_close(idx, ACCESS_SHARE_LOCK)
        };
        SiftStatus::Ok
    })?;
    Ok(out_unique)
}
