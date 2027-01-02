use super::*;
use sift_abi::PgList;
use sift_abi::handles::{SiftConnTags, SiftKeyMap, SiftMetaPageData};
use sift_pg_base::abi::consts_shared::FIRST_LOW_INVALID_HEAP_ATT;
use sift_pg_base::pg::ast::bms_iter;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_col::host::scope_pg::{ScopeColumn, ScopePgHost, SiftConnKeysC, SiftConnStampC};
use sift_pg_f1::abi::bm::SiftConnStampC as F1ConnStampC;
use sift_pg_f1::conn::SiftConnKeysC as F1ConnKeysC;

sift_pg_base::pg_plain_fns! {
    sift_sc_set_option(index: *mut HostRel, text: *const c_char, eb: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus => {
        super::memo::sift_pg_f1_col_set_option(index.cast(), c"scope".as_ptr().cast_mut().cast(), text.cast_mut().cast(), eb)
    };
    make_def_elem(name: *const c_char, val: *const c_char) -> *mut RawVoid => {
        let d = palloc0(size_of::<DefElem>()).cast::<DefElem>();
        ((*d).type_, (*d).defname, (*d).arg, (*d).location) = (NodeTag::T_DefElem, name.cast_mut(), makeString(val.cast_mut()).cast(), -1);
        d.cast()
    };
}

sift_pg_base::pg_try_status_fns! {
    #[cfg(feature = "testing")]
    sift_sc_wait_lock() => { sift_pg_base::pg::externs::sift_test_phase_wait(20); };
    sift_sc_spec(index: *mut HostRel, ord: i32, count: *mut i32, spec: *mut *mut SiftScopeSpec) => {
        let specs = crate::agg::plan::pb::exports::sift_scope_specs(&*index).cast::<ScopeSpecsRaw>();
        *count = if specs.is_null() { 0 } else { (*specs).n };
        *spec = if ord >= 0 && ord < *count { (*specs).s[ord as usize].cast() } else { ptr::null_mut() };
    };
    sift_sc_has_specs(index: *mut HostRel, present: *mut bool) => {
        *present = !crate::agg::plan::pb::exports::sift_scope_specs(&*index).is_null();
    };
    sift_sc_column(rel: *mut HostRel, att: i16, out: *mut ScopeColumn) => {
        let r: Relation = rel.cast();
        let (rid, role) = (RelationGetRelid(r), GetUserId());
        let fa = if att > 0 { TupleDescAttr(RelationGetDescr(r), (att - 1) as usize) } else { ptr::null_mut() };
        let o = &mut *out;
        o.is_virtual = !fa.is_null() && attr_is_virtual(&*fa);
        o.selectable = pg_class_aclcheck(rid, role, ACL_SELECT as u64) == AclResult::ACLCHECK_OK
            || (!fa.is_null() && pg_attribute_aclcheck(rid, att, role, ACL_SELECT as u64) == AclResult::ACLCHECK_OK);
        o.rls = check_enable_rls(rid, INVALID_OID, true) == RLS_ENABLED;
        o.temporary = (*(*r).rd_rel).relpersistence == TEMP_REL_PERSISTENCE;
        o.refusal = if !fa.is_null() { crate::agg::plan::scope::keymap::sift_keymap_column_refusal((*fa).atttypid, (*fa).attcollation) } else { ptr::null() };
        o.label = if !fa.is_null() { format_type_be((*fa).atttypid) } else { GetUserNameFromId(role, false) };
        o.typid = if !fa.is_null() { (*fa).atttypid } else { INVALID_OID };
        (o.partition, o.row_security) = ((*(*r).rd_rel).relispartition, (*(*r).rd_rel).relrowsecurity);
    };
    sift_sc_memo_hashes(index: u32, btree: u32, ihash: *mut u32, bhash: *mut u32) => {
        if !BTREE_MEMO_HOOKED.swap(true, Ordering::Relaxed) {
            sift_pg_runtime::crt::dispatch::sift_syscache_register(SysCacheIdentifier::RELOID.0 as i32, Some(btree_memo_inval), 0);
        }
        *ihash = GetSysCacheHashValue(SysCacheIdentifier::RELOID, ObjectIdGetDatum(index), 0, 0, 0);
        *bhash = GetSysCacheHashValue(SysCacheIdentifier::RELOID, ObjectIdGetDatum(btree), 0, 0, 0);
    };
    sift_sc_predicate(index: u32, pred: *mut *mut PgList) => { *pred = index_predicate(index).cast(); };
    sift_sc_predicate_text(index: u32, rel: *mut HostRel, text: *mut *mut c_char) => {
        let (r, pred): (Relation, *mut List) = (rel.cast(), index_predicate(index));
        *text = if !pred.is_null() {
            deparse_expression(make_ands_explicit(pred).cast(), deparse_context_for(RelationGetRelationName(r), RelationGetRelid(r)), false, false)
        } else { ptr::null_mut() };
    };
    sift_sc_predicate_attrs(index: u32, attrs: *mut i16, count: *mut i32) => {
        let mut atts: *mut Bitmapset = ptr::null_mut();
        *count = 0;
        pull_varattnos(index_predicate(index).cast(), 1, &raw mut atts);
        let out = counted_mut(attrs, 32usize);
        for x in bms_iter(atts) {
            if *count >= 32 { break; }
            out[*count as usize] = (x + FIRST_LOW_INVALID_HEAP_ATT) as i16;
            *count += 1;
        }
    };
    sift_sc_needs(needs: *mut PgList, rel: *mut HostRel, member: i16, key: i16, out: *mut *mut PgList) => {
        *out = crate::agg::plan::scope::keymap::sift_scope_keystore_needs(PgRef::from_raw(needs.cast()), PgRef::from_raw(rel), member, key).map_or(ptr::null_mut(), |p| p.as_ptr().cast());
    };
    sift_sc_ensure(needs: *mut PgList, index: *mut HostRel) => {
        sift_pg_col::ks_catalog::sift_keystore_ensure_all(needs, index);
        list_free_deep(needs.cast());
    };
    sift_sc_parent(rel: *mut HostRel, edge: *mut HostRel, out: *mut u32) => {
        let indrelid = (*(*edge.cast::<RelationData>()).rd_index).indrelid;
        let par = table_open(indrelid, AccessShareLock as c_int);
        sift_f2s3_jrnl_visit(KEEP_PARENT_KEY_VISIT_TAG, 1);
        let key = sift_pg_f1::conn::pg::io::sift_conn_parent_key(rel.as_ref(), indrelid);
        *out = sift_pg_f2_storage::storage::root::journal::identity::sift_f2_journal_bind_lock(&*par.cast::<HostRel>(), &*edge, key, c"connect".as_ptr()).unique_oid;
        table_close(par, NoLock as c_int);
    };
    sift_sc_index_ref(index: *mut HostRel, out: *mut *const c_char) => { *out = sift_pg_f1::build::pg::choices_par::sift_col_index_ref(&*index); };
    sift_sc_am(am: *mut u32) => { *am = (*sift_pg_runtime::crt::catalog_callbacks::sift_catalog()).scope_am; };
    sift_sc_memo_begin(ring: i32, generation: *mut u64) => {
        if IsTransactionState() { AcceptInvalidationMessages(); }
        *generation = scope_memo_gen(ring);
    };
    sift_sc_vouches(rel: *mut HostRel, heap: *mut HostRel, index: *mut HostRel, stamp: *const SiftConnStampC, snap: *mut HostSnap, why: *mut i32) => {
        let from = sift_pg_col::am::index_api::sift_scope_journal_read_stamp(rel.as_ref(), stamp.as_ref(), snap.as_ref());
        *why = sift_pg_f1::conn::pg::walk::sift_conn_vouches(heap.as_ref(), index.as_ref(), (&raw const from).cast::<F1ConnStampC>().as_ref(), snap.as_ref());
    };
    sift_sc_changed_by(rel: *mut HostRel, heap: *mut HostRel, index: *mut HostRel, stamp: *const SiftConnStampC, snap: *mut HostSnap, cap: u32, tags: *mut SiftConnTags, keys: *mut SiftConnKeysC, why: *mut i32) => {
        let from = sift_pg_col::am::index_api::sift_scope_journal_read_stamp(rel.as_ref(), stamp.as_ref(), snap.as_ref());
        *why = sift_pg_f1::conn::pg::walk::sift_conn_changed_by(heap.as_ref(), index.as_ref(), (&raw const from).cast::<F1ConnStampC>().as_ref(), snap.as_ref(), cap, true, tags.cast::<SiftConnTagsC>().as_mut(), keys.cast::<F1ConnKeysC>().as_mut());
    };
    sift_sc_group_members(heap: *mut HostRel, snap: *mut HostSnap, groups: *const SiftConnKeysC, btree: u32, cap: u32, key: i16, member: i16, members: *mut *mut i64, count: *mut u32) => {
        let mut buf = GmBuf { m: ptr::null_mut(), n: 0, space: 0, cap, over: false, member };
        if (*groups).n > 0 {
            let p = sift_pg_f1::conn::pg::fill::sift_conn_probe_begin_on(&*CurrentMemoryContext.cast(), &*heap, btree, key, &*snap);
            let mut scan = MaybeUninit::<sift_pg_f1::conn::pg::dispatch::SiftConnProbeScanC>::zeroed();
            sift_pg_f1::conn::pg::fill::sift_conn_probe_reads(p.as_mut(), member, 0);
            sift_pg_f1::conn::pg::fill::sift_conn_probe_open(p.as_ref(), scan.as_mut_ptr().as_mut());
            for &k in slice_i32((*groups).keys, (*groups).n as i32) {
                if buf.over { break; }
                sift_pg_f1::conn::pg::fill::sift_conn_probe_key(&*p, &mut *scan.as_mut_ptr(), k, member_of_group_cb, PgRef::from_raw((&raw mut buf).cast()));
            }
            sift_pg_f1::conn::pg::fill::sift_conn_probe_close(scan.as_mut_ptr().as_mut());
        }
        (*members, *count) = (buf.m, buf.n);
    };
    sift_sc_groups(index: *mut HostRel, ord: i32, km: *mut SiftKeyMap, snap: *mut HostSnap, keys: *const i64, nkeys: u32, result: *mut *mut i64, count: *mut u32) => {
        let heap = table_open(sift_pg_col::scope::tramps::sift_scope_fact_oid(index), AccessShareLock as c_int);
        *result = sift_pg_f1::leaf::reader_exports::sift_scope_groups(heap.cast::<HostRel>().as_ref(), index.as_ref(), ord, PgRef::from_raw(km.cast()), snap.as_ref(), keys, nkeys, count.as_mut());
        table_close(heap, NoLock as c_int);
    };
    sift_sc_lazy_tags(att: i16, arg: *mut RawVoid, tags: *mut *mut SiftConnTags) => {
        let t = palloc0(size_of::<SiftConnTagsC>()).cast::<SiftConnTagsC>();
        (*t).att = att;
        (*t).fill = Some(groups_fill_cb);
        (*t).arg = arg;
        *tags = t.cast();
    };
    sift_sc_enable(heap: *mut HostRel, index: *mut HostRel, read_after: bool, att: i16) => {
        LockRelationOid(RelationGetRelid(index.cast()), ShareUpdateExclusiveLock as c_int);
        let _ = sift_pg_f1::conn::pg::walk::sift_conn_enable(heap.as_ref(), index.as_ref(), read_after, att);
    };
    sift_sc_snapshot(snap: *mut *mut HostSnap) => {
        *snap = RegisterSnapshot(if IsInParallelMode() { GetActiveSnapshot() } else { GetTransactionSnapshot() }).cast();
    };
    sift_sc_paid(index: *mut HostRel, meta: *mut SiftMetaPageData, ord: i32, paid: *mut u64) => { *paid = sift_pg_f1::store::eng::sift_scope_paid(index, meta.cast(), ord); };
    sift_sc_kept(index: *mut HostRel, ord: i32, kept: *mut i32) => {
        let mut all = 0i32;
        let specs = crate::agg::plan::pb::exports::sift_scope_specs(&*index).cast::<ScopeSpecsRaw>();
        sift_pg_f1::leaf::reader_exports::sift_scope_columns(index.as_ref(), (*(*specs).s[ord as usize]).key_name, kept.as_mut(), Some(&mut all));
    };
    sift_sc_rows(rel: *mut HostRel, rows: *mut f64) => { *rows = sift_pg_f1::conn::pg::fill::sift_conn_rows_of(rel.as_ref()); };
    sift_sc_owner_specs(owner: u32, index: *mut HostRel, fact: *mut u32, count: *mut i32, out: *mut *mut *mut RawVoid) => {
        let text = owner_scope_text(owner, (*(*index.cast::<RelationData>()).rd_rel).relam, fact);
        let mut err: *const c_char = ptr::null();
        let specs = if !text.is_null() && cstr_lossy(text) != "off" {
            crate::agg::plan::pb::exports::sift_scope_parse(PgRef::from_raw(text), Some(&mut err)).cast::<ScopeSpecsRaw>()
        } else { ptr::null_mut() };
        *count = if specs.is_null() { 0 } else { (*specs).n };
        *out = if specs.is_null() { ptr::null_mut() } else { (*specs).s.as_mut_ptr().cast() };
    };
    sift_sc_comment(index: u32, out: *mut *mut c_char) => { *out = GetComment(index, RELATION_RELATION_ID, 0); };
    sift_sc_owner(relid: u32, owner: *mut bool) => { *owner = object_ownercheck(RELATION_RELATION_ID, relid, GetUserId()); };
    sift_sc_journal_name(rel: *mut HostRel, member: *const c_char, key: *const c_char, name: *mut *mut c_char) => {
        let r: Relation = rel.cast();
        let pair = std::ffi::CString::new(format!("{}_{}", cstr_lossy(member), cstr_lossy(key))).unwrap_or_default();
        *name = ChooseRelationName(RelationGetRelationName(r), pair.as_ptr(), c"sift_journal".as_ptr(), (*(*r).rd_rel).relnamespace, false);
    };
    sift_sc_create_journal(rel: *mut HostRel, m: *const c_char, k: *const c_char, sql: *const c_char, name: *mut c_char, empty: bool, out: *mut u32) => {
        let r: Relation = rel.cast();
        let relid = RelationGetRelid(r);
        let (stmt, em, ek) = (palloc0(size_of::<IndexStmt>()).cast::<IndexStmt>(), palloc0(size_of::<IndexElem>()).cast::<IndexElem>(), palloc0(size_of::<IndexElem>()).cast::<IndexElem>());
        ((*stmt).type_, (*em).type_, (*em).name, (*ek).type_, (*ek).name) = (NodeTag::T_IndexStmt, T_INDEX_ELEM, pstrdup(m), T_INDEX_ELEM, pstrdup(k));
        (*stmt).idxname = name;
        (*stmt).relation = makeRangeVar(get_namespace_name((*(*r).rd_rel).relnamespace), pstrdup(RelationGetRelationName(r)), -1);
        (*stmt).accessMethod = c"sift_col".as_ptr().cast_mut();
        (*stmt).indexParams = lappend(lappend(ptr::null_mut(), em.cast()), ek.cast());
        (*stmt).options = lappend(lappend(ptr::null_mut(), make_def_elem(c"track_changes".as_ptr(), c"ctid".as_ptr())), make_def_elem(c"connect".as_ptr(), c"off".as_ptr()));
        let stmt = transformIndexStmt(relid, stmt, sql);
        let prog = jprog_save();
        sift_col_journal_empty.store(empty, Ordering::Relaxed);
        sift_new_format_journal = true;
        let res = sift_pg_base::pg::pg_try_call(|| sift_pg_runtime::crt::catalog_callbacks::sift_create_index(relid, stmt.cast()));
        sift_col_journal_empty.store(false, Ordering::Relaxed);
        sift_new_format_journal = false;
        let addr = match res { Ok(a) => a, Err(e) => { reraise_err(e); return; } };
        jprog_restore(&prog);
        CommandCounterIncrement();
        if empty {
            let cx = if !PortalContext.is_null() { PortalContext } else { TopTransactionContext };
            let p = MemoryContextAlloc(cx, size_of::<PendingJournal>()).cast::<PendingJournal>();
            sift_pg_runtime::crt::catalog_callbacks::sift_index_set_state(addr.objectId, INDEX_DROP_CLEAR_VALID);
            CommandCounterIncrement();
            sift_pg_runtime::crt::dispatch::sift_xact_touch();
            if !PENDING_HOOKED.swap(true, Ordering::Relaxed) { sift_pg_runtime::crt::dispatch::sift_subxact_callback(Some(journal_subxact), ptr::null_mut()); }
            (*p).index = addr.objectId;
            (*p).gone = MemoryContextCallback { func: Some(journal_gone_cb), arg: p.cast(), next: ptr::null_mut() };
            crate::f2::scope::store::sibling::sift_rs_f2b_pending_journal_add(addr.objectId, GetCurrentSubTransactionId());
            MemoryContextRegisterResetCallback(cx, &raw mut (*p).gone);
        }
        sift_pg_f1::store::eng_tbl::sift_col_track_made(addr.objectId);
        let comment = std::ffi::CString::new(format!(
            "Journal of the pairs of \"{}\" ({}, {}), made by CREATE INDEX of a scope index and managed by sift: it records the pairs that change, and goes with the last scope index that uses it.",
            cstr_lossy(RelationGetRelationName(r)), cstr_lossy(m), cstr_lossy(k)
        )).unwrap_or_default();
        CreateComments(addr.objectId, RELATION_RELATION_ID, 0, comment.as_ptr());
        *out = addr.objectId;
    };
    sift_sc_managed_journals(journals: *mut *mut u32, count: *mut i32) => {
        let drel = table_open(DESCRIPTION_RELATION_ID, AccessShareLock as c_int);
        let mut key = [MaybeUninit::<ScanKeyData>::zeroed(); 2];
        let (mut n, mut cap, mut arr) = (0i32, 0i32, ptr::null_mut::<Oid>());
        ScanKeyInit(key[0].as_mut_ptr(), ANUM_PG_DESCRIPTION_CLASSOID, BTEqualStrategyNumber as u16, F_OIDEQ, ObjectIdGetDatum(RELATION_RELATION_ID));
        ScanKeyInit(key[1].as_mut_ptr(), ANUM_PG_DESCRIPTION_OBJSUBID, BTEqualStrategyNumber as u16, F_INT4EQ, Int32GetDatum(0));
        let scan = systable_beginscan(drel, INVALID_OID, false, ptr::null_mut(), 2, key.as_mut_ptr().cast());
        loop {
            let tup = systable_getnext(scan);
            if tup.is_null() { break; }
            let (d, mut nl) = (GETSTRUCT::<FormData_pg_description>(tup), false);
            let ds = heap_getattr(tup, c_int::from(ANUM_PG_DESCRIPTION_DESCRIPTION), RelationGetDescr(drel), &mut nl);
            if !nl {
                let cs = text_to_cstring(pg_detoast_datum_packed(ds as *mut varlena).cast());
                if crate::f2::scope::store::sibling::sift_rs_f2b_managed_journal_comment(cs) && get_rel_relkind((*d).objoid) == RELKIND_INDEX {
                    if n == cap {
                        cap = 8i32.max(cap * 2);
                        let bytes = (cap as usize) * size_of::<Oid>();
                        arr = if arr.is_null() { palloc(bytes) } else { repalloc_huge(arr.cast(), bytes) }.cast();
                    }
                    counted_mut(arr, cap)[n as usize] = (*d).objoid;
                    n += 1;
                }
            }
        }
        systable_endscan(scan);
        table_close(drel, AccessShareLock as c_int);
        (*journals, *count) = (arr, n);
    };
    sift_sc_journal_used(index: u32, used: *mut bool) => {
        *used = !sift_pg_f1::conn::pg::io::sift_conn_children(index).is_null() || !sift_pg_col::scope::tramps::sift_scope_users(index).is_null();
    };
    sift_sc_validate_group(heap: u32, xmin: *mut u32, journals: *const u32, count: i32) => {
        let jlist = slice_i32(journals, count);
        let mut group: *mut List = ptr::null_mut();
        for &oid in jlist { group = lappend_oid(group, oid); }
        let mut phase = JournalPhase { what: c"waiting for the writers of the table".as_ptr(), journal: jlist.first().copied().unwrap_or(INVALID_OID) };
        let mut cb = ErrorContextCallback { previous: error_context_stack, callback: Some(jphase_ctx_cb), arg: (&raw mut phase).cast() };
        error_context_stack = &raw mut cb;
        let res = sift_pg_base::pg::pg_try_call(|| {
            LockRelationOid(heap, ShareUpdateExclusiveLock as c_int);
            sift_pg_col::am::tramps::sift_col_drain_writers(heap, ShareLock as c_int);
            #[cfg(feature = "testing")]
            sift_pg_base::pg::externs::sift_test_phase_wait(6);
            phase.what = c"filling".as_ptr();
            let (snap, prog) = (RegisterSnapshot(GetLatestSnapshot()), jprog_save());
            PushActiveSnapshot(snap);
            scope_journal_fill(heap, group, snap);
            jprog_restore(&prog);
            PopActiveSnapshot();
            if *xmin == 0 || xid_precedes(*xmin, (*snap).xmin) { *xmin = (*snap).xmin; }
            UnregisterSnapshot(snap.cast());
        });
        error_context_stack = cb.previous;
        if let Err(e) = res { reraise_err(e); }
        list_free(group);
    };
    sift_sc_validate_finish(xmin: u32, journals: *const u32, count: i32) => {
        let mut phase = JournalPhase { what: c"waiting for the transactions with older snapshots".as_ptr(), journal: INVALID_OID };
        let mut cb = ErrorContextCallback { previous: error_context_stack, callback: Some(jphase_ctx_cb), arg: (&raw mut phase).cast() };
        error_context_stack = &raw mut cb;
        let res = sift_pg_base::pg::pg_try_call(|| WaitForOlderSnapshots(xmin, false));
        error_context_stack = cb.previous;
        if let Err(e) = res { reraise_err(e); }
        for &oid in slice_i32(journals, count) {
            sift_pg_runtime::crt::catalog_callbacks::sift_index_set_state(oid, INDEX_CREATE_SET_VALID);
            CommandCounterIncrement();
        }
    };
    sift_sc_implied(index: *mut HostRel, pred: *mut PgList, implied: *mut bool) => {
        let jp = RelationGetIndexPredicate(index.cast());
        *implied = jp.is_null() || predicate_implied_by(jp, pred.cast(), false);
    };
}

pub(crate) const SCOPE_PG: ScopePgHost = ScopePgHost {
    #[cfg(feature = "testing")]
    sift_sc_wait_lock,
    sift_sc_spec_view,
    sift_sc_pair,
    sift_sc_count_btree,
    sift_sc_memo_valid,
    sift_sc_register_groups,
    sift_sc_spec,
    sift_sc_has_specs,
    sift_sc_column,
    sift_sc_memo_hashes,
    sift_sc_predicate,
    sift_sc_predicate_text,
    sift_sc_predicate_attrs,
    sift_sc_needs,
    sift_sc_ensure,
    sift_sc_set_option,
    sift_sc_parent,
    sift_sc_index_ref,
    sift_sc_am,
    sift_sc_memo_begin,
    sift_sc_vouches,
    sift_sc_changed_by,
    sift_sc_group_members,
    sift_sc_groups,
    sift_sc_lazy_tags,
    sift_sc_enable,
    sift_sc_snapshot,
    sift_sc_paid,
    sift_sc_kept,
    sift_sc_rows,
    sift_sc_owner_specs,
    sift_sc_comment,
    sift_sc_owner,
    sift_sc_journal_name,
    sift_sc_create_journal,
    sift_sc_managed_journals,
    sift_sc_journal_used,
    sift_sc_validate_group,
    sift_sc_validate_finish,
    sift_sc_implied,
};
