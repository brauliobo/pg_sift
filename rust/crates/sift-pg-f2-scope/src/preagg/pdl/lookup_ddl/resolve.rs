use crate::preagg::pdl::lookup_ddl::*;
pub(super) fn find_journal(
    heap: *mut sift_abi::HostRel,
    ref_key: i16,
    ddl: bool,
    status: &mut c_int,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let heap_oid = rel_oid(heap.cast());
        let il = sift_pdl_pg_relation_get_index_list(heap.cast())?;
        let oids = il;
        let (mut candidate, mut found, mut ambiguous) = (0u32, ptr::null_mut(), false);
        let mut conflict_index: Option<String> = None;
        let mut conflict_att = 0i16;
        for i in 0..list_len(oids.cast()) {
            let oid = list_nth_oid(oids.cast(), i);
            let (ok, j) = list_lookup_open_index_rs(oid, ddl)?;
            if !ok {
                *status = PDL_LOOKUP_BUSY;
                break;
            }
            if j.is_null() {
                continue;
            }
            if journal_index_rs(j.cast(), heap_oid)?
                && !crate::host::sift_index_quarantined(j.cast())
            {
                let mut jid = CPdlJournalIdentity::default();
                sift_pdl_pg_f2_journal_resolve(
                    i64::from(ref_key),
                    heap.cast(),
                    j,
                    (&raw mut jid).cast(),
                    1,
                )?;
                let rdy = sift_pdl_pg_f2_journal_ready(heap.cast(), j)?;
                if rdy != 0 {
                    if jid.status == PDL_JID_OK {
                        if ddl {
                            let cl = sift_pdl_pg_conditional_lock_relation(
                                j,
                                PDL_SHARE_UPDATE_EXCL_LOCK,
                            )?;
                            if cl == 0 {
                                ereport_err(
                                    PDL_ERR_LOCK_NOT_AVAIL,
                                    &format!(
                                        "could not lock list_lookup journal \"{}\"",
                                        rel_name(j)
                                    ),
                                    None,
                                    None,
                                )?;
                            }
                            let mut jid2 = CPdlJournalIdentity::default();
                            sift_pdl_pg_f2_journal_resolve(
                                i64::from(ref_key),
                                heap.cast(),
                                j,
                                (&raw mut jid2).cast(),
                                1,
                            )?;
                            let rdy2 = sift_pdl_pg_f2_journal_ready(heap.cast(), j)?;
                            if !journal_index_rs(j.cast(), heap_oid)?
                                || rdy2 == 0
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
            sift_pdl_pg_index_close(j, PDL_ACCESS_SHARE_LOCK)?;
        }
        list_free_pg(oids.cast())?;
        if found.is_null() && ddl && candidate != 0 {
            sift_pdl_pg_lock_relation_oid(u64::from(heap_oid), PDL_SHARE_UPDATE_EXCL_LOCK)?;
            sift_pdl_pg_col_drain_writers(u64::from(heap_oid), PDL_SHARE_LOCK)?;
            sift_pdl_pg_lock_relation_oid(u64::from(heap_oid), PDL_SHARE_LOCK)?;
            found = sift_pdl_pg_try_index_open(u64::from(candidate), PDL_SHARE_UPDATE_EXCL_LOCK)?;
            if !found.is_null()
                && journal_index_rs(found.cast(), heap_oid)?
                && !crate::host::sift_index_quarantined(found.cast())
            {
                sift_pdl_pg_f2_track_install(heap.cast(), found, 0)?;
                sift_pdl_pg_f2_journal_enable(i64::from(ref_key), heap.cast(), found)?;
            } else if !found.is_null() {
                sift_pdl_pg_index_close(found, PDL_SHARE_UPDATE_EXCL_LOCK)?;
                found = ptr::null_mut();
            }
            sift_pdl_pg_unlock_relation_oid(u64::from(heap_oid), PDL_SHARE_LOCK)?;
        }
        if found.is_null() && ddl && candidate == 0 {
            if ambiguous {
                ereport_err(
                    PDL_ERR_AMBIGUOUS_COL,
                    &format!(
                        "list_lookup: {} has ambiguous journal key",
                        rel_name(heap.cast())
                    ),
                    None,
                    Some(
                        "Set track_changes on the sift_col index to the unique integer key column or add a primary key.",
                    ),
                )?;
            }
            if let Some(ci) = conflict_index {
                let an = sift_pdl_pg_get_attname(i64::from(conflict_att), u64::from(heap_oid))?;
                let attname = cstr_to_str(an);
                ereport_err(
                    PDL_ERR_OBJ_NOT_IN_STATE,
                    &format!(
                        "list_lookup: journal on \"{ci}\" is already bound to column \"{attname}\""
                    ),
                    None,
                    Some(&format!(
                        "Create another sift_col index on {} or use a matching key.",
                        rel_name(heap.cast())
                    )),
                )?;
            }
        }
        Ok(found)
    }
}
pub(super) fn resolve_col(
    rel: *mut sift_abi::HostRel,
    col: *const c_char,
    integer: bool,
    ddl: bool,
) -> Result<i16, SiftError> {
    unsafe {
        let an = sift_pdl_pg_attname_att_num(rel.cast(), col.cast_mut().cast())?;
        let att = an as i16;
        if att <= 0 {
            if ddl {
                ereport_err(
                    PDL_ERR_UNDEF_COL,
                    &format!(
                        "list_lookup: column {}.{} does not exist",
                        rel_name(rel.cast()),
                        cstr_to_str(col)
                    ),
                    None,
                    None,
                )?;
            }
            return Ok(0);
        }
        let raw_ty = sift_pdl_atttype(rel.cast(), (att - 1) as usize);
        let bt = sift_pdl_pg_get_base_type(raw_ty)?;
        let ty = bt as u32;
        let bad_ty = if integer {
            sift_pdl_integer_type(ty as usize) == 0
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
                        rel_name(rel.cast()),
                        cstr_to_str(col)
                    ),
                    None,
                    None,
                )?;
            }
            return Ok(0);
        }
        if !integer {
            let co = sift_pdl_pg_attcollation(i64::from(att), rel.cast())?;
            let det = sift_pdl_pg_get_collation_isdeterministic(co)?;
            if det == 0 {
                if ddl {
                    ereport_err(
                        PDL_ERR_FEATURE_NOT_SUPPORTED,
                        &format!(
                            "list_lookup column {}.{} must have deterministic collation",
                            rel_name(rel.cast()),
                            cstr_to_str(col)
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
}
pub(super) fn match_leaf(
    base: *const c_void,
    s: *const CColSchema,
    name: *const c_char,
    parent: c_int,
) -> Result<c_int, SiftError> {
    unsafe {
        let ncols = ((*s).ncols).max(0) as usize;
        let mut metas = Vec::with_capacity(ncols.max(1));
        for i in 0..ncols {
            let d = &*(*s).cols.cast::<CPdlColDef>().add(i);
            metas.push(CSchemaLeafMeta {
                att_name: sift_pdl_attname(base, (d.attno - 1) as usize) as *const c_char,
                path: d.path,
                parent: c_int::from(d.parent),
                lane: d.lane,
                derived: (d.flags & 96) != 0, // SIFT_COLD_DERIVED
                _pad: [0; 2],
            });
        }
        let mut idx = -1i32;
        (crate::host::sift_rs_lookup_match_leaf(
            metas.as_ptr(),
            ncols as c_int,
            name,
            parent,
            &mut idx,
        ))?;
        Ok(idx)
    }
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
        let a = sift_pdl_pg_conn_relation_oid(
            schema.cast_mut().cast(),
            name.cast_mut().cast(),
            u64::from(fact),
            PDL_ACCESS_SHARE_LOCK,
            u64::from(!ddl),
        )?;
        if a == 0 {
            return Ok(ptr::null_mut());
        }
        a as u32
    } else {
        let a = sift_pdl_pg_conn_relation_oid(
            schema.cast_mut().cast(),
            name.cast_mut().cast(),
            u64::from(fact),
            PDL_NO_LOCK,
            1,
        )?;
        let oid = a as u32;
        if oid == 0 {
            return Ok(ptr::null_mut());
        }
        let cl = sift_pdl_pg_conditional_lock_relation_oid(u64::from(oid), PDL_ACCESS_SHARE_LOCK)?;
        if cl == 0 {
            *status = PDL_LOOKUP_BUSY;
            return Ok(ptr::null_mut());
        }
        let a2 = sift_pdl_pg_conn_relation_oid(
            schema.cast_mut().cast(),
            name.cast_mut().cast(),
            u64::from(fact),
            PDL_NO_LOCK,
            1,
        )?;
        if a2 as u32 != oid {
            sift_pdl_pg_unlock_relation_oid(u64::from(oid), PDL_ACCESS_SHARE_LOCK)?;
            *status = PDL_LOOKUP_BUSY;
            return Ok(ptr::null_mut());
        }
        oid
    };
    sift_pdl_pg_relation_open(u64::from(oid), PDL_NO_LOCK, u64::from(true))
}
pub(crate) fn list_lookup_resolved_close_rs(
    r: &mut CPdlListLookupResolved,
    lock: u64,
) -> Result<(), SiftError> {
    for i in 0..2 {
        if !r.journal[i].is_null() {
            sift_pdl_pg_index_close(r.journal[i], lock)?;
        }
        if !r.heap[i].is_null() {
            sift_pdl_pg_relation_close(r.heap[i], lock)?;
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
    unsafe {
        let (index, base, s) = (source.index, source.base, source.schema);
        let d = &*source.decl.cast::<CListLookupDecl>();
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
            let lp = CString::new(format!("{}[]", cstr_to_str(d.list_path))).unwrap_or_default();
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
        let cols = (*s).cols.cast::<CPdlColDef>();
        let gdef: &CPdlColDef = &*cols.add(r.group as usize);
        let fkdef: &CPdlColDef = &*cols.add(r.fk as usize);
        let fk_ty_raw = sift_pdl_atttype(base, (fkdef.attno - 1) as usize);
        let bt = sift_pdl_pg_get_base_type(fk_ty_raw)?;
        let fk_int = sift_pdl_integer_type(bt as usize) != 0;
        let byp_bad = if !d.bypass.is_null() {
            if r.bypass < 0 {
                true
            } else {
                let bdef = cols.add(r.bypass as usize);
                let tk = sift_pdl_pg_f2_def_top_key(bdef.cast())?;
                tk == 0 || { (*bdef).kind != 1 } // SIFT_COLK_SCALAR == 1
            }
        } else {
            false
        };
        if gdef.kind != 2 || !fk_int || byp_bad {
            return bad_leaf();
        }
        for i in 0..2 {
            r.raw[i] = if !d.raw[i].is_null() {
                match_leaf(base, s, d.raw[i], r.group)?
            } else {
                -1
            };
            if !d.raw[i].is_null()
                && (r.raw[i] < 0 || { (*cols.add(r.raw[i] as usize)).col_type != 8 })
            {
                return bad_leaf();
            }
        }
        if !d.bypass.is_null() && !d.out[1].is_null() && d.raw[1].is_null() {
            return bad_leaf();
        }
        let wait_lock = ddl || (sift_pdl_parallel_worker() != 0 && !journals.is_null());
        let fact_oid = rel_indrelid(index.cast());
        let owner_oid = sift_pdl_owner(index.cast());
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
            let acl = sift_pdl_pg_pg_class_aclcheck(u64::from(oid), owner_oid)?;
            if acl == 0 {
                if !ddl {
                    return Ok(PDL_LOOKUP_BIND);
                }
                sift_pdl_pg_aclcheck_error(d.relation[i].cast())?;
            }
            if rel_kind(r.heap[i]) != PDL_RELKIND_RELATION
                || u64::from(rel_am(r.heap[i])) != PDL_HEAP_TABLE_AM_OID
            {
                if ddl {
                    ereport_err(
                        PDL_ERR_WRONG_OBJ_TYPE,
                        &format!(
                            "list_lookup: {} must be a heap table",
                            cstr_to_str(d.relation[i])
                        ),
                        None,
                        None,
                    )?;
                }
                return Ok(PDL_LOOKUP_BIND);
            }
        }
        r.entity_pk = resolve_col(r.heap[0].cast(), d.entity_pk, true, ddl)?;
        r.entity_attr = resolve_col(r.heap[0].cast(), d.entity_attr, false, ddl)?;
        r.lk_attr = resolve_col(r.heap[1].cast(), d.lk_attr, false, ddl)?;
        if r.entity_pk == 0 || r.entity_attr == 0 || r.lk_attr == 0 {
            return Ok(PDL_LOOKUP_BIND);
        }
        let uq = sift_pdl_pg_col_row_key_unique(i64::from(r.entity_pk), r.heap[0])?;
        r.unique = uq as u32;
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
                r.key[i] = resolve_col(r.heap[1].cast(), d.key[i], false, ddl)?;
                if r.key[i] == 0 {
                    return Ok(PDL_LOOKUP_BIND);
                }
            }
            if !d.out[i].is_null() {
                r.out[i] = resolve_col(r.heap[1].cast(), d.out[i], false, ddl)?;
                if r.out[i] == 0 {
                    return Ok(PDL_LOOKUP_BIND);
                }
            }
        }
        if ddl {
            if !d.where_sql.is_null() {
                let op = sift_pdl_pg_prepare_where(index.cast(), r.heap[1], d.where_sql.cast(), 1)?;
                r.qual = op.0;
                r.where_columns = op.1;
            }
        } else {
            if !list_lookup_predicate_rs(index, r.heap[1], d.where_sql, &mut r.qual)? {
                return Ok(PDL_LOOKUP_PREDICATE);
            }
            let _ = walk_where_value_atts(r.qual, (&raw mut r.where_value_atts).cast());
        }
        r.where_str = d.where_sql;
        let first = usize::from(rel_oid(r.heap[0]) > rel_oid(r.heap[1]));
        for j in 0..2 {
            let (i, mut st) = (first ^ j, PDL_LOOKUP_JOURNAL);
            let journal = if !journals.is_null() {
                let (ok, rel) = list_lookup_open_index_rs(*journals.add(i), wait_lock)?;
                if !ok {
                    return Ok(PDL_LOOKUP_BUSY);
                }
                rel
            } else {
                find_journal(
                    r.heap[i].cast(),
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
                    &format!(
                        "list_lookup: {} has no Format 2 key journal",
                        cstr_to_str(d.relation[i])
                    ),
                    None,
                    Some(
                        "Create a non-partial sift_col index on a table with an integer primary key.",
                    ),
                )?;
            }
            r.journal[i] = journal;
        }
        Ok(PDL_LOOKUP_OK)
    }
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
pub unsafe extern "C" fn sift_list_lookup_option(index: *mut sift_abi::HostRel) -> *const c_char {
    list_lookup_option_ptr(index.cast())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_list_lookup_source(
    index: *mut sift_abi::HostRel,
) -> CListLookupSource {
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
