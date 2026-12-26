//! Split submodule of `pdl_pg::lookup_ddl`.

use super::*;

pub(super) fn find_journal(
    heap: *mut c_void,
    ref_key: i16,
    ddl: bool,
    status: &mut c_int,
) -> Result<*mut c_void, SiftError> {
    let heap_oid = rel_oid(heap);
    let il = call_a(4, &[heap], &[], &[0])?;
    let oids = il.u[0] as *mut c_void;
    let mut candidate = 0u32;
    let mut found = ptr::null_mut();
    let mut ambiguous = false;
    let mut conflict_index: Option<String> = None;
    let mut conflict_att = 0i16;
    for i in 0..list_len(oids) {
        let oid = list_nth_oid(oids, i);
        let (ok, j) = list_lookup_open_index_rs(oid, ddl)?;
        if !ok {
            *status = PDL_LOOKUP_BUSY;
            break;
        }
        if j.is_null() {
            continue;
        }
        if journal_index_rs(j, heap_oid)?
            && !unsafe { crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined(j) }
        {
            let mut jid = CPdlJournalIdentity::default();
            let _jr = call_b(
                2,
                &[heap, j, (&raw mut jid).cast()],
                &[1],
                &[0, 5, i64::from(ref_key)],
            )?;
            let rdy = call_b(2, &[heap, j], &[], &[0, 6])?;
            if rdy.u[0] != 0 {
                if jid.status == PDL_JID_OK {
                    if ddl {
                        let cl = call_a(3, &[j], &[PDL_SHARE_UPDATE_EXCL_LOCK], &[14])?;
                        if cl.u[0] == 0 {
                            ereport_err(
                                PDL_ERR_LOCK_NOT_AVAIL,
                                &format!("could not lock list_lookup journal \"{}\"", rel_name(j)),
                                None,
                                None,
                            )?;
                        }
                        let mut jid2 = CPdlJournalIdentity::default();
                        let _jr2 = call_b(
                            2,
                            &[heap, j, (&raw mut jid2).cast()],
                            &[1],
                            &[0, 5, i64::from(ref_key)],
                        )?;
                        let rdy2 = call_b(2, &[heap, j], &[], &[0, 6])?;
                        if !journal_index_rs(j, heap_oid)?
                            || rdy2.u[0] == 0
                            || jid2.status != PDL_JID_OK
                        {
                            ereport_err(
                                PDL_ERR_OBJ_NOT_IN_STATE,
                                &format!(
                                    "list_lookup journal \"{}\" changed during binding",
                                    rel_name(j)
                                ),
                                None,
                                Some(
                                    "Verify track_changes on the journal and recreate the lookup index.",
                                ),
                            )?;
                        }
                    }
                    found = j;
                    break;
                }
                if ddl && jid.status == PDL_JID_CONFLICT && conflict_index.is_none() {
                    conflict_index = Some(rel_name(j));
                    conflict_att = jid.bound_attnum;
                } else if ddl && jid.status == PDL_JID_AMBIGUOUS {
                    ambiguous = true;
                }
            } else if ddl && candidate == 0 {
                if jid.status == PDL_JID_OK {
                    candidate = oid;
                } else if jid.status == PDL_JID_AMBIGUOUS {
                    ambiguous = true;
                } else if jid.status == PDL_JID_CONFLICT && conflict_index.is_none() {
                    conflict_index = Some(rel_name(j));
                    conflict_att = jid.bound_attnum;
                }
            }
        }
        rel_close_op(3, j, PDL_ACCESS_SHARE_LOCK)?;
    }
    list_free_pg(oids)?;
    if found.is_null() && ddl && candidate != 0 {
        let _l1 = call_a(
            3,
            &[],
            &[u64::from(heap_oid), PDL_SHARE_UPDATE_EXCL_LOCK],
            &[12],
        )?;
        let _dr = call_b(2, &[], &[u64::from(heap_oid), PDL_SHARE_LOCK], &[0, 10])?;
        let _l2 = call_a(3, &[], &[u64::from(heap_oid), PDL_SHARE_LOCK], &[12])?;
        found = rel_open_op(7, candidate, PDL_SHARE_UPDATE_EXCL_LOCK, false)?;
        if !found.is_null()
            && journal_index_rs(found, heap_oid)?
            && !unsafe { crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined(found) }
        {
            let _ti = call_b(2, &[heap, found], &[], &[0, 9])?;
            let _je = call_b(2, &[heap, found], &[], &[0, 8, i64::from(ref_key)])?;
        } else if !found.is_null() {
            rel_close_op(3, found, PDL_SHARE_UPDATE_EXCL_LOCK)?;
            found = ptr::null_mut();
        }
        let _ul = call_a(3, &[], &[u64::from(heap_oid), PDL_SHARE_LOCK], &[11])?;
    }
    if found.is_null() && ddl && candidate == 0 {
        if ambiguous {
            ereport_err(
                PDL_ERR_AMBIGUOUS_COL,
                &format!("list_lookup: {} has ambiguous journal key", rel_name(heap)),
                None,
                Some(
                    "Set track_changes on the sift_col index to the unique integer key column or add a primary key.",
                ),
            )?;
        }
        if let Some(ci) = conflict_index {
            let an = call_b(
                1,
                &[],
                &[u64::from(heap_oid)],
                &[5, 7, i64::from(conflict_att)],
            )?;
            let attname = unsafe { cstr_to_str(an.u[0] as *const c_char) };
            ereport_err(
                PDL_ERR_OBJ_NOT_IN_STATE,
                &format!(
                    "list_lookup: journal on \"{ci}\" is already bound to column \"{attname}\""
                ),
                None,
                Some(&format!(
                    "Create another sift_col index on {} or use a matching key.",
                    rel_name(heap)
                )),
            )?;
        }
    }
    Ok(found)
}

pub(super) fn resolve_col(
    rel: *mut c_void,
    col: *const c_char,
    integer: bool,
    ddl: bool,
) -> Result<i16, SiftError> {
    let an = call_b(1, &[rel, col.cast_mut().cast()], &[], &[5, 1])?;
    let att = an.u[0] as i16;
    if att <= 0 {
        if ddl {
            ereport_err(
                PDL_ERR_UNDEF_COL,
                &format!(
                    "list_lookup: column {}.{} does not exist",
                    rel_name(rel),
                    unsafe { cstr_to_str(col) }
                ),
                None,
                None,
            )?;
        }
        return Ok(0);
    }
    let raw_ty = qa(0, rel, (att - 1) as usize as *const c_void, 23);
    let bt = call_b(1, &[], &[raw_ty], &[5, 2])?;
    let ty = bt.u[0] as u32;
    let bad_ty = if integer {
        qb(1, ty as usize as *const c_void, ptr::null(), 17) == 0
    } else {
        ty != PDL_TEXTOID && ty != PDL_VARCHAROID
    };
    if bad_ty {
        if ddl {
            let kind = if integer {
                "integer"
            } else {
                "text or varchar"
            };
            ereport_err(
                PDL_ERR_DATATYPE_MISMATCH,
                &format!(
                    "list_lookup: {}.{} must be an existing {kind} column",
                    rel_name(rel),
                    unsafe { cstr_to_str(col) }
                ),
                None,
                None,
            )?;
        }
        return Ok(0);
    }
    if !integer {
        let co = call_b(1, &[rel], &[], &[5, 19, i64::from(att)])?;
        let det = call_b(1, &[], &[co.u[0]], &[5, 6])?;
        if det.u[0] == 0 {
            if ddl {
                ereport_err(
                    PDL_ERR_FEATURE_NOT_SUPPORTED,
                    &format!(
                        "list_lookup column {}.{} must have deterministic collation",
                        rel_name(rel),
                        unsafe { cstr_to_str(col) }
                    ),
                    None,
                    Some("Use a deterministic collation on list_lookup columns."),
                )?;
            }
            return Ok(0);
        }
    }
    Ok(att)
}

pub(super) fn match_leaf(
    base: *const c_void,
    s: *const CColSchema,
    name: *const c_char,
    parent: c_int,
) -> Result<c_int, SiftError> {
    let ncols = unsafe { (*s).ncols }.max(0) as usize;
    let mut metas = Vec::with_capacity(ncols.max(1));
    for i in 0..ncols {
        let d = unsafe { &*(*s).cols.cast::<CPdlColDef>().add(i) };
        metas.push(CSchemaLeafMeta {
            att_name: qa(0, base, (d.attno - 1) as usize as *const c_void, 22) as *const c_char,
            path: d.path,
            parent: c_int::from(d.parent),
            lane: d.lane,
            derived: (d.flags & 96) != 0, // SIFT_COLD_DERIVED
            _pad: [0; 2],
        });
    }
    let mut idx = -1i32;
    crate::guard::host_try(|eb| unsafe {
        crate::r3_f2_pc_ffi::lookup_decl_cache_ffi::sift_rs_lookup_match_leaf(
            metas.as_ptr().cast(),
            ncols as c_int,
            name,
            parent,
            &mut idx,
            eb,
        )
    })?;
    Ok(idx)
}

pub(super) fn open_lookup_heap(
    fact: u32,
    schema: *const c_char,
    name: *const c_char,
    ddl: bool,
    wait_lock: bool,
    status: &mut c_int,
) -> Result<*mut c_void, SiftError> {
    let oid = if wait_lock {
        let a = call_b(
            2,
            &[schema.cast_mut().cast(), name.cast_mut().cast()],
            &[u64::from(fact), PDL_ACCESS_SHARE_LOCK, u64::from(!ddl)],
            &[0, 12],
        )?;
        if a.u[0] == 0 {
            return Ok(ptr::null_mut());
        }
        a.u[0] as u32
    } else {
        let a = call_b(
            2,
            &[schema.cast_mut().cast(), name.cast_mut().cast()],
            &[u64::from(fact), PDL_NO_LOCK, 1],
            &[0, 12],
        )?;
        let oid = a.u[0] as u32;
        if oid == 0 {
            return Ok(ptr::null_mut());
        }
        let cl = call_a(3, &[], &[u64::from(oid), PDL_ACCESS_SHARE_LOCK], &[10])?;
        if cl.u[0] == 0 {
            *status = PDL_LOOKUP_BUSY;
            return Ok(ptr::null_mut());
        }
        let a2 = call_b(
            2,
            &[schema.cast_mut().cast(), name.cast_mut().cast()],
            &[u64::from(fact), PDL_NO_LOCK, 1],
            &[0, 12],
        )?;
        if a2.u[0] as u32 != oid {
            let _ul = call_a(3, &[], &[u64::from(oid), PDL_ACCESS_SHARE_LOCK], &[11])?;
            *status = PDL_LOOKUP_BUSY;
            return Ok(ptr::null_mut());
        }
        oid
    };
    rel_open_op(4, oid, PDL_NO_LOCK, true)
}

pub(crate) fn list_lookup_resolved_close_rs(
    r: &mut CPdlListLookupResolved,
    lock: u64,
) -> Result<(), SiftError> {
    for i in 0..2 {
        if !r.journal[i].is_null() {
            rel_close_op(3, r.journal[i], lock)?;
        }
        if !r.heap[i].is_null() {
            rel_close_op(5, r.heap[i], lock)?;
        }
    }
    Ok(())
}

pub(crate) fn list_lookup_resolve_rs(
    source: &CListLookupSource,
    r: &mut CPdlListLookupResolved,
    ddl: bool,
    journals: *const u32,
) -> Result<c_int, SiftError> {
    let index = source.index;
    let base = source.base;
    let s = source.schema;
    let d = unsafe { &*source.decl.cast::<CListLookupDecl>() };
    let bad_leaf = || -> Result<c_int, SiftError> {
        if ddl {
            ereport_err(
                PDL_ERR_UNDEF_COL,
                "list_lookup: invalid foreign key, list, element key or bypass leaf",
                None,
                None,
            )?;
        }
        Ok(PDL_LOOKUP_BIND)
    };
    r.fk = match_leaf(base, s, d.fk, -1)?;
    r.group = match_leaf(base, s, d.list_path, -1)?;
    if r.group < 0 {
        let lp =
            CString::new(format!("{}[]", unsafe { cstr_to_str(d.list_path) })).unwrap_or_default();
        r.group = match_leaf(base, s, lp.as_ptr(), -1)?;
    }
    r.bypass = if !d.bypass.is_null() {
        match_leaf(base, s, d.bypass, -1)?
    } else {
        -1
    };
    if r.fk < 0 || r.group < 0 {
        return bad_leaf();
    }
    let cols = unsafe { (*s).cols.cast::<CPdlColDef>() };
    let gdef: &CPdlColDef = unsafe { &*cols.add(r.group as usize) };
    let fkdef: &CPdlColDef = unsafe { &*cols.add(r.fk as usize) };
    let fk_ty_raw = qa(0, base, (fkdef.attno - 1) as usize as *const c_void, 23);
    let bt = call_b(1, &[], &[fk_ty_raw], &[5, 2])?;
    let fk_int = qb(1, bt.u[0] as usize as *const c_void, ptr::null(), 17) != 0;
    let byp_bad = if !d.bypass.is_null() {
        if r.bypass < 0 {
            true
        } else {
            let bdef = unsafe { cols.add(r.bypass as usize) };
            let tk = call_b(2, &[bdef.cast()], &[], &[0, 24])?;
            tk.u[0] == 0 || unsafe { (*bdef).kind != 1 } // SIFT_COLK_SCALAR == 1
        }
    } else {
        false
    };
    if gdef.kind != 2 || !fk_int || byp_bad {
        // SIFT_COLK_GROUP == 2
        return bad_leaf();
    }
    for i in 0..2 {
        r.raw[i] = if !d.raw[i].is_null() {
            match_leaf(base, s, d.raw[i], r.group)?
        } else {
            -1
        };
        if !d.raw[i].is_null()
            && (r.raw[i] < 0 || unsafe { (*cols.add(r.raw[i] as usize)).col_type != 8 })
        {
            // SIFT_COLT_TEXT == 7
            return bad_leaf();
        }
    }
    if !d.bypass.is_null() && !d.out[1].is_null() && d.raw[1].is_null() {
        return bad_leaf();
    }
    let wait_lock = ddl || (qa(1, ptr::null(), ptr::null(), 10) != 0 && !journals.is_null());
    let fact_oid = rel_indrelid(index);
    let owner_oid = qa(0, index, ptr::null(), 5);
    for i in 0..2 {
        let mut st = PDL_LOOKUP_BIND;
        r.heap[i] = open_lookup_heap(
            fact_oid,
            d.schema[i],
            d.relation[i],
            ddl,
            wait_lock,
            &mut st,
        )?;
        if r.heap[i].is_null() {
            return Ok(st);
        }
        let oid = rel_oid(r.heap[i]);
        if oid == fact_oid {
            if ddl {
                ereport_err(
                    PDL_ERR_INVALID_OBJ_DEF,
                    "list_lookup relations must differ from the indexed table",
                    None,
                    None,
                )?;
            }
            return Ok(PDL_LOOKUP_BIND);
        }
        let acl = call_b(1, &[], &[u64::from(oid), owner_oid], &[5, 0])?;
        if acl.u[0] == 0 {
            if !ddl {
                return Ok(PDL_LOOKUP_BIND);
            }
            let _ae = call_a(2, &[d.relation[i].cast_mut().cast()], &[], &[7])?;
        }
        if rel_kind(r.heap[i]) != PDL_RELKIND_RELATION
            || u64::from(rel_am(r.heap[i])) != PDL_HEAP_TABLE_AM_OID
        {
            if ddl {
                ereport_err(
                    PDL_ERR_WRONG_OBJ_TYPE,
                    &format!("list_lookup: {} must be a heap table", unsafe {
                        cstr_to_str(d.relation[i])
                    }),
                    None,
                    None,
                )?;
            }
            return Ok(PDL_LOOKUP_BIND);
        }
    }
    r.entity_pk = resolve_col(r.heap[0], d.entity_pk, true, ddl)?;
    r.entity_attr = resolve_col(r.heap[0], d.entity_attr, false, ddl)?;
    r.lk_attr = resolve_col(r.heap[1], d.lk_attr, false, ddl)?;
    if r.entity_pk == 0 || r.entity_attr == 0 || r.lk_attr == 0 {
        return Ok(PDL_LOOKUP_BIND);
    }
    let uq = call_b(2, &[r.heap[0]], &[], &[0, 15, i64::from(r.entity_pk)])?;
    r.unique = uq.u[0] as u32;
    if r.unique == 0 {
        if ddl {
            ereport_err(
                PDL_ERR_INVALID_OBJ_DEF,
                "list_lookup entity key must be unique",
                None,
                None,
            )?;
        }
        return Ok(PDL_LOOKUP_BIND);
    }
    for i in 0..2 {
        if !d.key[i].is_null() {
            r.key[i] = resolve_col(r.heap[1], d.key[i], false, ddl)?;
            if r.key[i] == 0 {
                return Ok(PDL_LOOKUP_BIND);
            }
        }
        if !d.out[i].is_null() {
            r.out[i] = resolve_col(r.heap[1], d.out[i], false, ddl)?;
            if r.out[i] == 0 {
                return Ok(PDL_LOOKUP_BIND);
            }
        }
    }
    if ddl {
        if !d.where_str.is_null() {
            let op = call_b(
                1,
                &[index, r.heap[1], d.where_str.cast_mut().cast()],
                &[1],
                &[1],
            )?;
            r.qual = op.p[3];
            r.where_columns = op.p[4];
        }
    } else {
        if !list_lookup_predicate_rs(index, r.heap[1], d.where_str, &mut r.qual)? {
            return Ok(PDL_LOOKUP_PREDICATE);
        }
        let _ = walk_where_value_atts(r.qual, (&raw mut r.where_value_atts).cast());
    }
    r.where_str = d.where_str;
    let first = usize::from(rel_oid(r.heap[0]) > rel_oid(r.heap[1]));
    for j in 0..2 {
        let i = first ^ j;
        let mut st = PDL_LOOKUP_JOURNAL;
        let journal = if !journals.is_null() {
            let (ok, rel) = list_lookup_open_index_rs(unsafe { *journals.add(i) }, wait_lock)?;
            if !ok {
                return Ok(PDL_LOOKUP_BUSY);
            }
            rel
        } else {
            find_journal(
                r.heap[i],
                if i == 0 { r.entity_pk } else { 0 },
                ddl,
                &mut st,
            )?
        };
        if journal.is_null() {
            if !ddl {
                return Ok(st);
            }
            ereport_err(
                PDL_ERR_UNDEF_OBJ,
                &format!("list_lookup: {} has no Format 2 key journal", unsafe {
                    cstr_to_str(d.relation[i])
                }),
                None,
                Some("Create a non-partial sift_col index on a table with an integer primary key."),
            )?;
        }
        r.journal[i] = journal;
    }
    Ok(PDL_LOOKUP_OK)
}

/* ---- C-ABI Exports ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_validate_list_lookup(value: *const c_char) {
    if !value.is_null() {
        pg_call(|| {
            let _ = list_lookup_parse_rs(value, c"".as_ptr())?;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_option(index: *mut c_void) -> *const c_char {
    list_lookup_option_ptr(index)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_source(index: *mut c_void) -> CListLookupSource {
    let mut out = CListLookupSource {
        index: ptr::null_mut(),
        base: ptr::null_mut(),
        schema: ptr::null(),
        decl: ptr::null(),
    };
    pg_call(|| {
        out = list_lookup_source_rs(index)?;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_parse(
    p: *const c_char,
    unnest: *const c_char,
) -> *mut c_void {
    pg_call_val(|| list_lookup_parse_rs(p, unnest))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_validate(value: *const c_char) {
    if !value.is_null() {
        pg_call(|| {
            let _ = list_lookup_parse_rs(value, ptr::null())?;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_prepare_error(code: c_int) -> bool {
    list_lookup_prepare_error_rs(code)
}
