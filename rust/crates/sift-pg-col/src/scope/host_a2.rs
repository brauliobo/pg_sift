use super::ffi;
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, attribute_info, cm_rel_info, sift_cpg_get_attnum,
    sift_cpg_index_close, sift_cpg_index_open, sift_cpg_pfree, sift_cpg_rel_name, sift_cpg_rel_oid,
    sift_cpg_table_close, sift_cpg_table_open, sift_r3_lock_rel_name_try,
};
use crate::ks::ks_dep_scan;
use crate::leaves::access;
use crate::scope::declaration::{
    PairBtreeCand, check_same_type, check_select, cstr_lossy, notice, raise, read_spec,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use std::ffi::CString;
use std::format;
pub(super) unsafe fn check_readable_notice(
    arg_spec: *mut c_void,
    arg_rel: *mut sift_abi::HostRel,
    arg_hop: i64,
    arg_a: i64,
    arg_b: i64,
) -> Result<(), SiftError> {
    unsafe {
        check_select(arg_spec.cast(), arg_rel.cast(), arg_a as i16)?;
        check_select(arg_spec.cast(), arg_rel.cast(), arg_b as i16)?;
        let mut column = ffi::ScopeColumn::default();
        host_result!(ffi::sift_sc_column(arg_rel.cast(), 0, &mut column))?;
        let sv = read_spec(arg_spec.cast(), arg_hop);
        if column.rls {
            let kn = cstr_lossy(sv.key_name);
            let rname = cstr_lossy(sift_cpg_rel_name(arg_rel.cast()));
            return host_result!(raise(
                17,
                &format!("scope \"{kn}\": row-level security applies to \"{rname}\" for this role"),
                Some(
                    "The segments of a scope index hold every pair of the relation, which the policies hide from this role."
                ),
                Some(
                    "Build the index with a role the policies do not apply to (the owner of the relation or a role with BYPASSRLS)."
                ),
            ));
        }
        if column.row_security {
            let kn = cstr_lossy(sv.key_name);
            let rname = cstr_lossy(sift_cpg_rel_name(arg_rel.cast()));
            let msg = CString::new(format!(
                "scope \"{kn}\": \"{rname}\" has row-level security enabled"
            ))
            .unwrap();
            let det = c"A statement of a role the policies apply to reads its join to the relation as written.";
            return host_result!(crate::pg_prim::sift_cpg_ereport_msg(
                18,
                msg.as_ptr(),
                det.as_ptr(),
                ptr::null()
            ));
        }
        Ok(())
    }
}
#[derive(Copy, Clone, Debug)]
pub(super) struct PairBtreeCands {
    pub(super) candidates: *mut c_void,
    pub(super) count: u64,
    pub(super) named: bool,
}
pub(super) unsafe fn pair_btree_cands(
    arg_rel: *mut c_void,
    arg_spec: *mut c_void,
    arg_hop: i64,
    arg_member: i64,
    arg_key: i64,
) -> Result<PairBtreeCands, SiftError> {
    unsafe {
        let sv = read_spec(arg_spec.cast(), arg_hop);
        let mut eb = SiftErrBuf::default();
        let (oids, n) = crate::common::rel_index_oids(arg_rel.cast(), &mut eb)
            .map_err(|st| SiftError::from_err_buf(st, &eb))?;
        let arr = if n > 0 {
            match crate::common::palloc_array::<PairBtreeCand>(n, false, &mut eb) {
                Ok(p) => p.cast::<c_void>(),
                Err(st) => {
                    sift_cpg_pfree(oids.cast());
                    return Err(SiftError::from_err_buf(st, &eb));
                }
            }
        } else {
            ptr::null_mut()
        };
        let cands = arr.cast::<PairBtreeCand>();
        for (i, &ioid) in sift_pg_base::guard::opt_slice(oids, n).iter().enumerate() {
            let idx = match host_out(ptr::null_mut(), |out, eb| {
                sift_cpg_index_open(ioid, ACCESS_SHARE_LOCK, out, eb)
            }) {
                Ok(v) => v,
                Err(e) => {
                    sift_cpg_pfree(oids.cast());
                    return Err(e);
                }
            };
            let mut is_unique = false;
            let pair = ffi::sift_sc_pair(idx, arg_member as i16, arg_key as i16, &mut is_unique);
            let pq_b0 = access::sift_cm_partial(idx.cast());
            let named = !sv.index_name.is_null()
                && core::ffi::CStr::from_ptr(sift_cpg_rel_name(idx)).to_bytes()
                    == core::ffi::CStr::from_ptr(sv.index_name).to_bytes();
            sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
            *cands.add(i) = PairBtreeCand {
                oid: ioid,
                ok: pair,
                named,
                has_pred: pq_b0,
                is_unique,
            };
        }
        if !oids.is_null() {
            sift_cpg_pfree(oids.cast());
        }
        Ok(PairBtreeCands {
            candidates: arr.cast(),
            count: n as u64,
            named: !sv.index_name.is_null(),
        })
    }
}
pub(super) unsafe fn pair_btree_err(
    arg_spec: *mut c_void,
    arg_hop: i64,
    arg_reason: i64,
) -> Result<(), SiftError> {
    unsafe {
        let sv = read_spec(arg_spec.cast(), arg_hop);
        let (kn, rn, ra, rb, iname) = (
            cstr_lossy(sv.key_name),
            cstr_lossy(sv.name),
            cstr_lossy(sv.a),
            cstr_lossy(sv.b),
            cstr_lossy(sv.index_name),
        );
        match arg_reason {
            1 => host_result!(raise(
                2,
                &format!(
                    "scope \"{kn}\": index \"{iname}\" is not a valid immediate btree on exactly ({ra}, {rb})"
                ),
                None,
                Some(&format!(
                    "Name a btree of {rn} on its member and scope key columns, in either order; it may be unique or not, and partial."
                )),
            )),
            2 => host_result!(raise(
                6,
                &format!("scope \"{kn}\": \"{rn}\" has no index \"{iname}\""),
                None,
                Some("USING names a btree of the scope relation."),
            )),
            3 | 4 => {
                let u = if arg_reason == 4 { "" } else { "unique " };
                host_result!(raise(
                    18,
                    &format!("scope \"{kn}\": \"{rn}\" has two partial {u}btrees on ({ra}, {rb})"),
                    None,
                    Some(
                        "The predicate of the btree says which rows are pairs: name the one that does with USING <index> after the columns."
                    ),
                ))
            }
            _ => Ok(()),
        }
    }
}
pub(super) unsafe fn find_recorded_btree(
    arg_rel: *mut c_void,
    arg_owner: u64,
    arg_member: i64,
    arg_key: i64,
) -> Result<u32, SiftError> {
    unsafe {
        let roid = sift_cpg_rel_oid(arg_rel.cast());
        let mut eb = SiftErrBuf::default();
        let (edges, n) = ks_dep_scan(arg_owner as u32, false, b'n', true, true, &mut eb)
            .map_err(|s| SiftError::from_err_buf(s, &eb))?;
        let mut found = 0u32;
        let res = (|| -> Result<(), SiftError> {
            for i in 0..n {
                let edge = *edges.add(i);
                let mut qk = crate::ks::KsRelation::default();
                host_result!(crate::ks::sift_ks_relation(edge, &mut qk))?;
                if !qk.found || qk.kind != b'i' {
                    continue;
                }
                let mut edge_heap = 0;
                if ffi::sift_sc_index_heap(edge, true, &mut edge_heap, &mut eb) != SiftStatus::Ok
                    || edge_heap != roid
                {
                    continue;
                }
                let idx = host_out(ptr::null_mut(), |out, eb| {
                    sift_cpg_index_open(edge, ACCESS_SHARE_LOCK, out, eb)
                })?;
                let mut is_unique = false;
                let pair =
                    ffi::sift_sc_pair(idx, arg_member as i16, arg_key as i16, &mut is_unique);
                sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
                if pair {
                    found = edge;
                    break;
                }
            }
            Ok(())
        })();
        if !edges.is_null() {
            sift_cpg_pfree(edges.cast());
        }
        res.map(|()| found)
    }
}
pub(super) unsafe fn table_pairs_btree(
    arg_fact: *mut c_void,
    arg_spec: *mut c_void,
) -> Result<(*mut c_void, i16, i16, u32), SiftError> {
    unsafe {
        let foid = sift_cpg_rel_oid(arg_fact.cast());
        let sv = read_spec(arg_spec.cast(), 0);
        let mut eb = SiftErrBuf::default();
        let roid = crate::common::resolve_scope_rel(
            foid,
            sv.schema,
            sv.name,
            ACCESS_SHARE_LOCK,
            true,
            &mut eb,
        )
        .map_err(|st| SiftError::from_err_buf(st, &eb))?;
        let (mut rel, mut a, mut b, mut bt) = (ptr::null_mut(), 0i16, 0i16, 0u32);
        if roid != 0 && roid != foid {
            rel = host_out(ptr::null_mut(), |out, eb| {
                sift_cpg_table_open(roid, ACCESS_SHARE_LOCK, out, eb)
            })?;
            a = sift_cpg_get_attnum(roid, sv.a);
            b = sift_cpg_get_attnum(roid, sv.b);
            let rinfo = cm_rel_info(rel);
            if rinfo.plain_heap && a > 0 && b > 0 && a != b {
                let qa = attribute_info(rinfo.desc, a);
                let qb = attribute_info(rinfo.desc, b);
                if qa.not_null && qb.not_null {
                    let (oids, n) = match crate::common::rel_index_oids(rel, &mut eb) {
                        Ok(v) => v,
                        Err(st) => {
                            sift_cpg_table_close(rel, NO_LOCK);
                            return Err(SiftError::from_err_buf(st, &eb));
                        }
                    };
                    let scan = (|| -> Result<(), SiftError> {
                        for i in 0..n {
                            let ioid = *oids.add(i);
                            let idx = host_out(ptr::null_mut(), |out, eb| {
                                sift_cpg_index_open(ioid, ACCESS_SHARE_LOCK, out, eb)
                            })?;
                            let mut is_unique = false;
                            let pair = ffi::sift_sc_pair(idx, a, b, &mut is_unique);
                            let pq_b0 = access::sift_cm_partial(idx.cast());
                            let plain = pair
                                && is_unique
                                && !pq_b0
                                && (sv.index_name.is_null()
                                    || core::ffi::CStr::from_ptr(sift_cpg_rel_name(idx))
                                        .to_bytes()
                                        == core::ffi::CStr::from_ptr(sv.index_name).to_bytes());
                            sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
                            if plain {
                                bt = ioid;
                                break;
                            }
                        }
                        Ok(())
                    })();
                    if !oids.is_null() {
                        sift_cpg_pfree(oids.cast());
                    }
                    if let Err(e) = scan {
                        sift_cpg_table_close(rel, NO_LOCK);
                        return Err(e);
                    }
                }
            }
            if bt == 0 {
                sift_cpg_table_close(rel, NO_LOCK);
                rel = ptr::null_mut();
            }
        }
        Ok((rel.cast(), a, b, bt))
    }
}
pub(super) unsafe fn no_recorded_err(
    arg_index: *mut sift_abi::HostRel,
    arg_spec: *mut c_void,
    arg_hop: i64,
) -> Result<(), SiftError> {
    unsafe {
        let sv = read_spec(arg_spec.cast(), arg_hop);
        let index_ref = host_out(ptr::null(), |out, eb| {
            ffi::sift_sc_index_ref(arg_index.cast(), out, eb)
        })?;
        let (kn, iname, ra, rb) = (
            cstr_lossy(sv.key_name),
            cstr_lossy(sift_cpg_rel_name(arg_index.cast())),
            cstr_lossy(sv.a),
            cstr_lossy(sv.b),
        );
        let (rn, iref) = (cstr_lossy(sv.name), cstr_lossy(index_ref));
        host_result!(raise(
            6,
            &format!(
                "scope \"{kn}\": index \"{iname}\" has no recorded btree on ({ra}, {rb}) of \"{rn}\""
            ),
            None,
            Some(&format!("REINDEX INDEX {iref} records it again.")),
        ))
    }
}
pub(super) unsafe fn choose_err_or_notice(
    arg_spec: *mut c_void,
    arg_hop: i64,
    arg_rel: *mut sift_abi::HostRel,
    arg_btree: u64,
    arg_reason: i64,
) -> Result<(), SiftError> {
    unsafe {
        let sv = read_spec(arg_spec.cast(), arg_hop);
        let (kn, rn, ra, rb, iname) = (
            cstr_lossy(sv.key_name),
            cstr_lossy(sv.name),
            cstr_lossy(sv.a),
            cstr_lossy(sv.b),
            cstr_lossy(sv.index_name),
        );
        if arg_reason == 1 {
            let bn = host_out(ptr::null_mut(), |out, eb| {
                sift_r3_lock_rel_name_try(arg_btree as u32, out, eb)
            })?;
            let bns = cstr_lossy(bn);
            host_result!(raise(
                2,
                &format!(
                    "scope \"{kn}\": the scope segments were written under the pairs of \"{bns}\", not \"{iname}\""
                ),
                None,
                Some(
                    "Change the btree that defines the pairs with DROP INDEX and CREATE INDEX of this index, or make the index again without the scope and with it."
                ),
            ))
        } else if arg_reason == 2 {
            host_result!(raise(
                6,
                &format!("scope \"{kn}\": \"{rn}\" has no btree index on ({ra}, {rb})"),
                None,
                Some(&format!(
                    "CREATE UNIQUE INDEX on {rn} ({ra}, {rb}), or make them its primary key: an immediate btree on exactly those two columns (a non-unique one makes the pairs a multiset of rows)."
                )),
            ))
        } else {
            let what = ["direct pairs", "joined pairs", "via relation"][(arg_hop as usize).min(2)];
            let bt = arg_btree as u32;
            let text = host_out(ptr::null_mut(), |out, eb| {
                ffi::sift_sc_predicate_text(bt, arg_rel.cast(), out, eb)
            })?;
            let bn = host_out(ptr::null_mut(), |out, eb| {
                sift_r3_lock_rel_name_try(bt, out, eb)
            })?;
            let bns = cstr_lossy(bn);
            let idx = host_out(ptr::null_mut(), |out, eb| {
                sift_cpg_index_open(bt, ACCESS_SHARE_LOCK, out, eb)
            })?;
            let mut is_unique = false;
            ffi::sift_sc_pair(idx, 0, 0, &mut is_unique);
            sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
            let pred_txt = if text.is_null() {
                std::string::String::new()
            } else {
                format!(" that satisfy {}", cstr_lossy(text))
            };
            if !is_unique {
                let label = if !sv.has_joined { "pairs" } else { what };
                host_result!(notice(
                    &format!(
                        "scope \"{kn}\": the {label} of \"{rn}\" ({ra}, {rb}) are the distinct rows of its non-unique btree \"{bns}\"{pred_txt}"
                    ),
                    Some(
                        "A pair may be several rows: a read with the meaning of IN or EXISTS counts a fact once, a join counts it once for each row and runs as written."
                    ),
                    None,
                ))
            } else if !sv.has_joined {
                host_result!(notice(
                    &format!(
                        "scope \"{kn}\": the pairs of \"{rn}\" are the rows of its unique btree \"{bns}\"{pred_txt}"
                    ),
                    None,
                    None,
                ))
            } else {
                host_result!(notice(
                    &format!(
                        "scope \"{kn}\": the {what} of \"{rn}\" ({ra}, {rb}) are the rows of its unique btree \"{bns}\"{pred_txt}"
                    ),
                    None,
                    None,
                ))
            }
        }
    }
}
pub(super) unsafe fn check_join_types(
    spec: *mut sift_abi::handles::SiftAggSpec,
    rels: &[*mut c_void; 3],
    atts: &[[i16; 2]; 3],
) -> Result<(), SiftError> {
    for (label, left, latt, right, ratt) in [
        ("via", 1, 0, 2, 0),
        ("member", 0, 0, 2, 1),
        ("scope key", 0, 1, 1, 1),
    ] {
        unsafe {
            check_same_type(
                spec,
                label,
                rels[left],
                atts[left][latt],
                rels[right],
                atts[right][ratt],
            )?;
        }
    }
    Ok(())
}
pub(super) unsafe fn check_predicate(
    arg_spec: *mut c_void,
    arg_direct: *mut c_void,
    arg_btree: u32,
) -> Result<(), SiftError> {
    let mut attrs = [0i16; 32];
    let n = host_out(0, |out, eb| unsafe {
        ffi::sift_sc_predicate_attrs(arg_btree, attrs.as_mut_ptr(), out, eb)
    })?;
    for &att in &attrs[..n as usize] {
        unsafe { check_select(arg_spec.cast(), arg_direct.cast(), att)? };
    }
    Ok(())
}
