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
use std::ffi::CString;
use std::format;
pub(super) unsafe fn check_readable_notice(
    arg_spec: *mut c_void,
    arg_rel: *mut sift_abi::HostRel,
    arg_hop: i64,
    arg_a: i64,
    arg_b: i64,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    crate::try_status!(unsafe { check_select(arg_spec.cast(), arg_rel.cast(), arg_a as i16, eb) });
    crate::try_status!(unsafe { check_select(arg_spec.cast(), arg_rel.cast(), arg_b as i16, eb) });
    let mut column = ffi::ScopeColumn::default();
    crate::try_status!(unsafe { ffi::sift_sc_column(arg_rel.cast(), 0, &mut column, eb) });
    let sv = unsafe { read_spec(arg_spec.cast(), arg_hop) };
    if column.rls {
        let kn = unsafe { cstr_lossy(sv.key_name) };
        let rname = unsafe { cstr_lossy(sift_cpg_rel_name(arg_rel.cast())) };
        return unsafe {
            raise(
                17,
                &format!("scope \"{kn}\": row-level security applies to \"{rname}\" for this role"),
                Some(
                    "The segments of a scope index hold every pair of the relation, which the policies hide from this role.",
                ),
                Some(
                    "Build the index with a role the policies do not apply to (the owner of the relation or a role with BYPASSRLS).",
                ),
                eb,
            )
        };
    }
    if column.row_security {
        let kn = unsafe { cstr_lossy(sv.key_name) };
        let rname = unsafe { cstr_lossy(sift_cpg_rel_name(arg_rel.cast())) };
        let msg = CString::new(format!(
            "scope \"{kn}\": \"{rname}\" has row-level security enabled"
        ))
        .unwrap();
        let det = c"A statement of a role the policies apply to reads its join to the relation as written.";
        return unsafe {
            crate::pg_prim::sift_cpg_ereport_msg(18, msg.as_ptr(), det.as_ptr(), ptr::null(), eb)
        };
    }
    SiftStatus::Ok
}
pub(super) struct PairBtreeCandsArgs<'a0, 'a1, 'a2> {
    pub(super) arg_rel: *mut c_void,
    pub(super) arg_spec: *mut c_void,
    pub(super) arg_hop: i64,
    pub(super) arg_member: i64,
    pub(super) arg_key: i64,
    pub(super) out_candidates: &'a0 mut *mut c_void,
    pub(super) out_count: &'a1 mut u64,
    pub(super) out_named: &'a2 mut bool,
    pub(super) eb: *mut SiftErrBuf,
}
pub(super) unsafe fn pair_btree_cands(
    PairBtreeCandsArgs {
        arg_rel,
        arg_spec,
        arg_hop,
        arg_member,
        arg_key,
        out_candidates,
        out_count,
        out_named,
        eb,
    }: PairBtreeCandsArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let rel = arg_rel;
        let sv = read_spec(arg_spec.cast(), arg_hop);
        let (oids, n) =
            sift_pg_base::try_status!(value, crate::common::rel_index_oids(rel.cast(), &mut *eb));
        let arr = if n > 0 {
            match crate::common::palloc_array::<PairBtreeCand>(n, false, &mut *eb) {
                Ok(p) => p.cast::<c_void>(),
                Err(st) => {
                    sift_cpg_pfree(oids.cast());
                    return st;
                }
            }
        } else {
            ptr::null_mut()
        };
        let open_or_free = |oid: u32| -> Result<*mut c_void, SiftStatus> {
            let mut idx = ptr::null_mut();
            let st = sift_cpg_index_open(oid, ACCESS_SHARE_LOCK, &mut idx, eb);
            if st != SiftStatus::Ok {
                sift_cpg_pfree(oids.cast());
                return Err(st);
            }
            Ok(idx.cast())
        };
        let cands = arr.cast::<PairBtreeCand>();
        for (i, &ioid) in sift_pg_base::guard::opt_slice(oids, n).iter().enumerate() {
            let idx = sift_pg_base::try_status!(value, open_or_free(ioid));
            let mut is_unique = false;
            let pair = ffi::sift_sc_pair(
                idx.cast(),
                arg_member as i16,
                arg_key as i16,
                &mut is_unique,
            );
            let pq_b0 = access::sift_cm_partial(idx);
            let named = !sv.index_name.is_null()
                && core::ffi::CStr::from_ptr(sift_cpg_rel_name(idx.cast())).to_bytes()
                    == core::ffi::CStr::from_ptr(sv.index_name).to_bytes();
            sift_cpg_index_close(idx.cast(), ACCESS_SHARE_LOCK);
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
        *out_candidates = arr.cast();
        *out_count = n as u64;
        *out_named = !sv.index_name.is_null();
        SiftStatus::Ok
    }
}
pub(super) unsafe fn pair_btree_err(
    arg_spec: *mut c_void,
    arg_hop: i64,
    arg_reason: i64,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sv = read_spec(arg_spec.cast(), arg_hop);
        let kn = cstr_lossy(sv.key_name);
        let rn = cstr_lossy(sv.name);
        let ra = cstr_lossy(sv.a);
        let rb = cstr_lossy(sv.b);
        let iname = cstr_lossy(sv.index_name);
        match arg_reason {
            1 => raise(
                2,
                &format!(
                    "scope \"{kn}\": index \"{iname}\" is not a valid immediate btree on exactly ({ra}, {rb})"
                ),
                None,
                Some(&format!(
                    "Name a btree of {rn} on its member and scope key columns, in either order; it may be unique or not, and partial."
                )),
                eb,
            ),
            2 => raise(
                6,
                &format!("scope \"{kn}\": \"{rn}\" has no index \"{iname}\""),
                None,
                Some("USING names a btree of the scope relation."),
                eb,
            ),
            3 | 4 => {
                let u = if arg_reason == 4 { "" } else { "unique " };
                raise(
                    18,
                    &format!("scope \"{kn}\": \"{rn}\" has two partial {u}btrees on ({ra}, {rb})"),
                    None,
                    Some(
                        "The predicate of the btree says which rows are pairs: name the one that does with USING <index> after the columns.",
                    ),
                    eb,
                )
            }
            _ => SiftStatus::Ok,
        }
    }
}
pub(super) unsafe fn find_recorded_btree(
    arg_rel: *mut c_void,
    arg_owner: u64,
    arg_member: i64,
    arg_key: i64,
    out_btree: &mut u64,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let rel = arg_rel;
    let roid = unsafe { sift_cpg_rel_oid(rel.cast()) };
    let (edges, n) = match unsafe { ks_dep_scan(arg_owner as u32, false, b'n', true, true, eb) } {
        Ok(v) => v,
        Err(s) => return s,
    };
    let mut found = 0u32;
    for i in 0..n {
        let edge = unsafe { *edges.add(i) };
        let mut qk = crate::ks::KsRelation::default();
        crate::try_status!(unsafe { crate::ks::sift_ks_relation(edge, &mut qk, eb) });
        if !qk.found || qk.kind != b'i' {
            continue;
        }
        let mut edge_heap = 0;
        if unsafe { ffi::sift_sc_index_heap(edge, true, &mut edge_heap, eb) } != SiftStatus::Ok
            || edge_heap != roid
        {
            continue;
        }
        let mut idx = ptr::null_mut();
        let st = unsafe { sift_cpg_index_open(edge, ACCESS_SHARE_LOCK, &mut idx, eb) };
        if st != SiftStatus::Ok {
            unsafe { sift_cpg_pfree(edges.cast()) };
            return st;
        }
        let mut is_unique = false;
        let pair =
            unsafe { ffi::sift_sc_pair(idx, arg_member as i16, arg_key as i16, &mut is_unique) };
        unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
        if pair {
            found = edge;
            break;
        }
    }
    if !edges.is_null() {
        unsafe { sift_cpg_pfree(edges.cast()) };
    }
    *out_btree = found as u64;
    SiftStatus::Ok
}
pub(super) unsafe fn table_pairs_btree(
    arg_fact: *mut c_void,
    arg_spec: *mut c_void,
    out_relation: &mut *mut c_void,
    out_a: &mut i64,
    out_b: &mut i64,
    out_btree: &mut u64,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let fact = arg_fact;
    let foid = unsafe { sift_cpg_rel_oid(fact.cast()) };
    let sv = unsafe { read_spec(arg_spec.cast(), 0) };
    let roid = match unsafe {
        crate::common::resolve_scope_rel(foid, sv.schema, sv.name, ACCESS_SHARE_LOCK, true, eb)
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let (mut rel, mut a, mut b, mut bt) = (ptr::null_mut(), 0i16, 0i16, 0u32);
    if roid != 0 && roid != foid {
        crate::try_status!(unsafe { sift_cpg_table_open(roid, ACCESS_SHARE_LOCK, &mut rel, eb) });
        a = unsafe { sift_cpg_get_attnum(roid, sv.a) };
        b = unsafe { sift_cpg_get_attnum(roid, sv.b) };
        let rinfo = unsafe { cm_rel_info(rel) };
        if rinfo.plain_heap && a > 0 && b > 0 && a != b {
            let qa = unsafe { attribute_info(rinfo.desc, a) };
            let qb = unsafe { attribute_info(rinfo.desc, b) };
            if qa.not_null && qb.not_null {
                let (oids, n) = match unsafe { crate::common::rel_index_oids(rel, eb) } {
                    Ok(v) => v,
                    Err(st) => {
                        unsafe { sift_cpg_table_close(rel, NO_LOCK) };
                        return st;
                    }
                };
                for i in 0..n {
                    let ioid = unsafe { *oids.add(i) };
                    let mut idx = ptr::null_mut();
                    let st = unsafe { sift_cpg_index_open(ioid, ACCESS_SHARE_LOCK, &mut idx, eb) };
                    if st != SiftStatus::Ok {
                        unsafe {
                            sift_cpg_pfree(oids.cast());
                            sift_cpg_table_close(rel, NO_LOCK)
                        };
                        return st;
                    }
                    let mut is_unique = false;
                    let pair = unsafe { ffi::sift_sc_pair(idx, a, b, &mut is_unique) };
                    let pq_b0 = unsafe { access::sift_cm_partial(idx.cast()) };
                    let plain = pair
                        && is_unique
                        && !pq_b0
                        && (sv.index_name.is_null()
                            || unsafe {
                                core::ffi::CStr::from_ptr(sift_cpg_rel_name(idx)).to_bytes()
                                    == core::ffi::CStr::from_ptr(sv.index_name).to_bytes()
                            });
                    unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                    if plain {
                        bt = ioid;
                        break;
                    }
                }
                if !oids.is_null() {
                    unsafe { sift_cpg_pfree(oids.cast()) };
                }
            }
        }
        if bt == 0 {
            unsafe { sift_cpg_table_close(rel, NO_LOCK) };
            rel = ptr::null_mut();
        }
    }
    *out_relation = rel.cast();
    *out_a = a as i64;
    *out_b = b as i64;
    *out_btree = bt as u64;
    SiftStatus::Ok
}
pub(super) unsafe fn no_recorded_err(
    arg_index: *mut sift_abi::HostRel,
    arg_spec: *mut c_void,
    arg_hop: i64,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sv = read_spec(arg_spec.cast(), arg_hop);
        let mut index_ref = ptr::null();
        crate::try_status!(ffi::sift_sc_index_ref(arg_index.cast(), &mut index_ref, eb));
        let (kn, iname, ra, rb) = (
            cstr_lossy(sv.key_name),
            cstr_lossy(sift_cpg_rel_name(arg_index.cast())),
            cstr_lossy(sv.a),
            cstr_lossy(sv.b),
        );
        let (rn, iref) = (cstr_lossy(sv.name), cstr_lossy(index_ref));
        raise(
            6,
            &format!(
                "scope \"{kn}\": index \"{iname}\" has no recorded btree on ({ra}, {rb}) of \"{rn}\""
            ),
            None,
            Some(&format!("REINDEX INDEX {iref} records it again.")),
            eb,
        )
    }
}
pub(super) unsafe fn choose_err_or_notice(
    arg_spec: *mut c_void,
    arg_hop: i64,
    arg_rel: *mut sift_abi::HostRel,
    arg_btree: u64,
    arg_reason: i64,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sv = read_spec(arg_spec.cast(), arg_hop);
        let kn = cstr_lossy(sv.key_name);
        let rn = cstr_lossy(sv.name);
        let ra = cstr_lossy(sv.a);
        let rb = cstr_lossy(sv.b);
        let iname = cstr_lossy(sv.index_name);
        if arg_reason == 1 {
            let mut bn = ptr::null_mut();
            crate::try_status!(sift_r3_lock_rel_name_try(arg_btree as u32, &mut bn, eb));
            let bns = cstr_lossy(bn);
            raise(
                2,
                &format!(
                    "scope \"{kn}\": the scope segments were written under the pairs of \"{bns}\", not \"{iname}\""
                ),
                None,
                Some(
                    "Change the btree that defines the pairs with DROP INDEX and CREATE INDEX of this index, or make the index again without the scope and with it.",
                ),
                eb,
            )
        } else if arg_reason == 2 {
            raise(
                6,
                &format!("scope \"{kn}\": \"{rn}\" has no btree index on ({ra}, {rb})"),
                None,
                Some(&format!(
                    "CREATE UNIQUE INDEX on {rn} ({ra}, {rb}), or make them its primary key: an immediate btree on exactly those two columns (a non-unique one makes the pairs a multiset of rows)."
                )),
                eb,
            )
        } else {
            let what = ["direct pairs", "joined pairs", "via relation"][(arg_hop as usize).min(2)];
            let (bt, mut text) = (arg_btree as u32, ptr::null_mut());
            crate::try_status!(ffi::sift_sc_predicate_text(
                bt,
                arg_rel.cast(),
                &mut text,
                eb
            ));
            let mut bn = ptr::null_mut();
            crate::try_status!(sift_r3_lock_rel_name_try(bt, &mut bn, eb));
            let bns = cstr_lossy(bn);
            let mut idx = ptr::null_mut();
            crate::try_status!(sift_cpg_index_open(bt, ACCESS_SHARE_LOCK, &mut idx, eb));
            let mut is_unique = false;
            ffi::sift_sc_pair(idx, 0, 0, &mut is_unique);
            let uniq = is_unique;
            sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
            let pred_txt = if text.is_null() {
                std::string::String::new()
            } else {
                format!(" that satisfy {}", cstr_lossy(text))
            };
            if !uniq {
                let label = if !sv.has_joined { "pairs" } else { what };
                notice(
                    &format!(
                        "scope \"{kn}\": the {label} of \"{rn}\" ({ra}, {rb}) are the distinct rows of its non-unique btree \"{bns}\"{pred_txt}"
                    ),
                    Some(
                        "A pair may be several rows: a read with the meaning of IN or EXISTS counts a fact once, a join counts it once for each row and runs as written.",
                    ),
                    None,
                    eb,
                )
            } else if !sv.has_joined {
                notice(
                    &format!(
                        "scope \"{kn}\": the pairs of \"{rn}\" are the rows of its unique btree \"{bns}\"{pred_txt}"
                    ),
                    None,
                    None,
                    eb,
                )
            } else {
                notice(
                    &format!(
                        "scope \"{kn}\": the {what} of \"{rn}\" ({ra}, {rb}) are the rows of its unique btree \"{bns}\"{pred_txt}"
                    ),
                    None,
                    None,
                    eb,
                )
            }
        }
    }
}
pub(super) unsafe fn check_join_types(
    spec: *mut sift_abi::handles::SiftAggSpec,
    rels: &[*mut c_void; 3],
    atts: &[[i16; 2]; 3],
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    for (label, left, latt, right, ratt) in [
        ("via", 1, 0, 2, 0),
        ("member", 0, 0, 2, 1),
        ("scope key", 0, 1, 1, 1),
    ] {
        crate::try_status!(unsafe {
            check_same_type(
                spec,
                label,
                rels[left],
                atts[left][latt],
                rels[right],
                atts[right][ratt],
                eb,
            )
        });
    }
    SiftStatus::Ok
}
pub(super) unsafe fn check_predicate(
    arg_spec: *mut c_void,
    arg_direct: *mut c_void,
    arg_btree: u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let mut attrs = [0i16; 32];
    let mut n = 0;
    crate::try_status!(unsafe {
        ffi::sift_sc_predicate_attrs(arg_btree, attrs.as_mut_ptr(), &mut n, eb)
    });
    for &att in &attrs[..n as usize] {
        crate::try_status!(unsafe { check_select(arg_spec.cast(), arg_direct.cast(), att, eb) });
    }
    SiftStatus::Ok
}
