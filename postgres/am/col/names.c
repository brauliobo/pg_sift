#include "table/f1/ffi.h"
#include "core/pg.h"
#include "bm25/ffi.h"
#include "access/visibilitymap.h"
#include "catalog/pg_am.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_subscription_rel.h"
#include "catalog/pg_trigger.h"
#include "col/ffi.h"
#include "col/f1/ffi.h"
#include "col/f2/ffi.h"
#include "commands/event_trigger.h"
#include "commands/extension.h"
#include "commands/tablecmds.h"
#include "core/ffi.h"
#include "core/scan_types.h"
#include "core/maint/ffi.h"
#include "executor/spi.h"
#include "parser/parse_clause.h"
#include "parser/parse_collate.h"
#include "parser/parse_relation.h"
#include "table/f2/ffi.h"
#include "tcop/pquery.h"
#include "utils/typcache.h"
#include "utils/rls.h"
#include "utils/varlena.h"
#include "postgres/pg_exec_group.h"
#include "core/sift.h"
#include <math.h>
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "funcapi.h"
#include "nodes/nodeFuncs.h"
#include "nodes/supportnodes.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "pgstat.h"
#include "storage/bufmgr.h"
#include "storage/predicate.h"
#include "tsearch/ts_public.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/ruleutils.h"
#include "utils/selfuncs.h"
#include "agg/ffi.h"
#include "core/cachebudget.h"
#include <lz4.h>
#include <zstd.h>
#include "postgres/callbacks/am.h"
#define J_OF(idx) (sift_col_ops(idx)->journal)
SiftStatus sift_cm_peek_format(void *idx, uint64 *out_u0, uint64 *out_u1, uint64 *out_u2, SiftErrBuf *eb) {
	CF_TRY(eb, SiftMetaPeek p = sift_meta_peek_format(idx);
		   ((*out_u0 = p.status), (*out_u1 = p.major), (*out_u2 = p.flags)));
}
SiftStatus sift_r3_lock_is_plain_heap_try(uint32 oid, bool *out_plain, SiftErrBuf *err) {
	CF_TRY(err, HeapTuple t = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) oid));
		   *out_plain = HeapTupleIsValid(t) && ((Form_pg_class) GETSTRUCT(t))->relkind == RELKIND_RELATION &&
						((Form_pg_class) GETSTRUCT(t))->relam == HEAP_TABLE_AM_OID &&
						!((Form_pg_class) GETSTRUCT(t))->relispartition;
		   if (HeapTupleIsValid(t))
			ReleaseSysCache(t));
}
SiftStatus sift_cm_refuse_alter(void *p0, void *p1, SiftErrBuf *eb) { CF_TRY(eb, sift_lane_alter_refuse(p0, p1)); }
bool sift_cm_reindexing(void *p0) { return ReindexIsProcessingIndex(RelationGetRelid((Relation) p0)); }
SiftStatus sift_cm_relation_am(uint64 oid, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = get_rel_relam((Oid) oid))); }
SiftStatus sift_r3_lock_rel_name_try(uint32 oid, void **out, SiftErrBuf *err) { CF_TRY(err, (*out = get_rel_name((Oid) oid))); }
SiftStatus sift_cm_relation_oid(uint64 hoid, void *schema, void *name, int64 lockmode, bool missing_ok, uint64 *result_out, SiftErrBuf *eb) {
	CF_TRY(eb, (*result_out = sift_conn_relation_oid((Oid) hoid, schema, name, (LOCKMODE) lockmode, missing_ok)));
}
SiftStatus sift_cm_relation_options(void *p0, bool *out_b0, uint64 *out_u0, SiftErrBuf *eb) {
	CF_TRY(eb, Oid rid = RelationGetRelid((Relation) p0);
		   HeapTuple t = SearchSysCache1(RELOID, ObjectIdGetDatum(rid));
		   SIFT_INVARIANT(HeapTupleIsValid(t), "sift_col: the pg_class row of index %u exists", rid);
		   Datum d = SysCacheGetAttr(RELOID, t, Anum_pg_class_reloptions, out_b0);
		   (*out_u0 = *out_b0 ? 0 : PointerGetDatum(PG_DETOAST_DATUM_COPY(d))), ReleaseSysCache(t));
}
SiftStatus sift_cm_root_tuples(void *p0, uint64 blk, void *p1, SiftErrBuf *eb)
{
	CF_TRY(eb, Buffer buf = ReadBuffer(p0, (BlockNumber) blk); LockBuffer(buf, BUFFER_LOCK_SHARE),
															   heap_get_root_tuples(BufferGetPage(buf), p1),
															   UnlockReleaseBuffer(buf));
}
SiftStatus sift_r3_pred_handed_sel_try(void *root, void *p1, bool infix, double *out_sel, SiftErrBuf *err) { CF_TRY(err, const IndexPath *path = p1;
	List *quals = NIL;
	foreach_node(IndexClause, ic, path->indexclauses)
	foreach_node(RestrictInfo, ri, ic->indexquals) {
	const OpExpr *oe = (const OpExpr *) ri->clause;
	Expr *handed = NULL;
	if (IsA(oe, OpExpr) && list_length(oe->args) == 2 && IsA(lsecond(oe->args), Const) && !((const Const *) lsecond(oe->args))->constisnull && get_op_opfamily_strategy(oe->opno, path->indexinfo->opfamily[ic->indexcol]) == COL_STRAT_LIKE) {
	const Const *cn = lsecond(oe->args);
	const char *pat = TextDatumGetCString(cn->constvalue);
	char *hpat = NULL;
	int kind = 0;
	SIFT_RS_CALL(NULL, sift_rs_col_like_handed_pattern(pat, (int) strlen(pat), infix, &hpat, &kind, &_sift_eb));
	if (kind == 1)
	handed = make_opclause(oe->opno, oe->opresulttype, false, linitial(oe->args), (Expr *) makeConst(cn->consttype, cn->consttypmod, cn->constcollid, -1, CStringGetTextDatum(hpat), false, false), oe->opcollid, oe->inputcollid);
	else if (kind == 2) {
	NullTest *nt = makeNode(NullTest);
	(nt->arg = linitial(oe->args)), (nt->nulltesttype = IS_NOT_NULL), (nt->location = -1), (handed = (Expr *) nt);
	}
	}
	quals = lappend(quals, handed ? (Node *) handed : (Node *) ri);
	}
	*out_sel = quals == NIL ? 1.0 : clauselist_selectivity(root, quals, path->indexinfo->rel->relid, JOIN_INNER, NULL));
}
SiftStatus sift_cm_sql_callback(bool b2, uint64 relid, uint64 u1, int64 sql_fn, void *fcinfo, uint64 *result_out, SiftErrBuf *eb) {
	CF_TRY(eb, SiftErrCtx ctx;
		   (void) (b2 ? (sift_errctx_push_diagnostic(&ctx, (Oid) relid), 0) : 0,
				   (*result_out = sift_col_ops_of_major((uint16) u1)->sql((SiftColSqlFn) sql_fn, fcinfo)),
				   b2 ? (sift_errctx_pop(&ctx), 0) : 0));
}
SiftStatus sift_cm_storage_info(void *p0, bool *out_b0, bool *out_b1, bool *out_b2, void **out_p1, SiftErrBuf *eb) {
	CF_TRY(eb, SiftApiAm am;
	Relation rel = p0;
	(*out_b0 = sift_api_am_of(rel, &am) && am != SIFT_API_BM25),
												(*out_b1 = *out_b0 && sift_api_am_is_derived(am)),
												(*out_b2 = RELKIND_HAS_STORAGE(rel->rd_rel->relkind)),
												(*out_p1 = *out_b1 ? (void *) sift_api_am_name(am) : NULL));
}
SiftStatus sift_cm_text_length(void *p0, int64 i1, int64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = pg_mbstrlen_with_len(p0, (int) i1))); }
SiftStatus sift_cm_try_lock(void *parent, int64 SHARE_LOCK, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = ConditionalLockRelation(parent, (LOCKMODE) SHARE_LOCK))); }
SiftStatus sift_r3_lock_conditional_oid_try(uint32 oid, int mode, bool *out_ok, SiftErrBuf *err) { CF_TRY(err, (*out_ok = ConditionalLockRelationOid((Oid) oid, (LOCKMODE) mode))); }
SiftStatus sift_cm_try_open(uint64 relid, int64 lockmode, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = try_relation_open((Oid) relid, (LOCKMODE) lockmode))); }
SiftStatus sift_r3_pred_tz_to_date_try(size_t d, int32 *out_day, bool *out_valid_neighbors, SiftErrBuf *err) {
	CF_TRY(err, DateADT day = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, (Datum) d));
		   ((*out_day = day), (*out_valid_neighbors = IS_VALID_DATE(day - 1) && IS_VALID_DATE(day + 1))));
}
SiftStatus sift_cm_unchanged(void *p1, void *heap, void *stamp, void *snap, bool *out_b1, bool *out_b0, SiftErrBuf *eb) {
	CF_TRY(eb, ((*out_b1 = J_OF(p1)->unchanged != NULL),
				(*out_b0 = *out_b1 && J_OF(p1)->unchanged(heap, p1, stamp, snap))));
}
SiftStatus sift_r3_lock_unlock_oid_try(uint32 oid, int mode, SiftErrBuf *err) { CF_TRY(err, UnlockRelationOid((Oid) oid, (LOCKMODE) mode)); }
SiftStatus sift_r3_lock_wait_for_lockers_try(uint32 relid, int mode, SiftErrBuf *err) {
	CF_TRY(err, LOCKTAG tag;
	SET_LOCKTAG_RELATION(tag, MyDatabaseId, (Oid) relid);
		   WaitForLockers(tag, (LOCKMODE) mode, false));
}
bool sift_r3_th_is_binary_upgrade(void) { return IsBinaryUpgrade; }
void sift_r3_th_list_free_deep(void *list) { list_free_deep(list); }
void sift_r3_th_usleep(int64 usec) { pg_usleep(usec); }
SiftStatus sift_cm_reindex_heap(uint64 copy, uint64 u1, uint64 *result_out, SiftErrBuf *eb) {
	CF_TRY(
		eb, if (ActivePortal && ActivePortal->commandTag == CMDTAG_REINDEX) {
			CommandCounterIncrement();
			if (get_rel_relam((Oid) copy) == (Oid) u1 && get_rel_relkind((Oid) copy) == RELKIND_INDEX) {
				HeapTuple tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((Oid) copy));
				SIFT_INVARIANT(HeapTupleIsValid(tup), "created index has no pg_index row");
				(*result_out = ((Form_pg_index) GETSTRUCT(tup))->indisready
								   ? InvalidOid
								   : ((Form_pg_index) GETSTRUCT(tup))->indrelid),
					ReleaseSysCache(tup);
			}
		});
}
SiftStatus sift_r3_th_drop_trigger(void *index, uint32 trig_oid, SiftErrBuf *err) {
	CF_TRY(err,
		   sift_undepend(RelationRelationId, RelationGetRelid((Relation) index), DEPENDENCY_NORMAL, TriggerRelationId, (Oid) trig_oid),
		   CommandCounterIncrement(), sift_col_track_delete_trigger((Oid) trig_oid));
}
SiftStatus sift_r3_th_enable_trigger(void *p0, uint32 relid, void *name, SiftErrBuf *err) {
	CF_TRY(err, Relation heap = p0,
		   rel = (Oid) relid == RelationGetRelid(heap) ? heap : table_open((Oid) relid, AccessShareLock);
		   (void) (EnableDisableTrigger(rel, name, InvalidOid, TRIGGER_FIRES_ALWAYS, false, false,
										ShareRowExclusiveLock),
				   rel != heap ? (table_close(rel, NoLock), 0) : 0));
}
SiftStatus sift_r3_th_list_append_ptr(void *list, void *p, bool unique, void **out_list, SiftErrBuf *err) {
	*out_list = list;
	CF_TRY(err, (*out_list = unique ? list_append_unique_ptr(list, p) : lappend(list, p)));
}
SiftStatus sift_cm_th_list_to_ptr_array(void *p0, void **out_p1, int64 *out_i0, SiftErrBuf *eb)
{
	CF_TRY(eb, int n = list_length(p0);
	int i = 0;
	void **arr = n > 0 ? palloc(n * sizeof(void *)) : NULL;
		   foreach_ptr(void, p, (const List *) p0) arr[i++] = p;
		   (*out_p1 = (void *) arr), (*out_i0 = n));
}
SiftStatus sift_r3_th_lock_to_arm_heap(void *heap, uint32 relid, SiftErrBuf *err)
{
	CF_TRY(err, (!CheckRelationLockedByMe(heap, ShareRowExclusiveLock, true) &&
						 !ConditionalLockRelationOid((Oid) relid, ShareRowExclusiveLock)
					 ? (sift_col_drain_writers((Oid) relid, ShareRowExclusiveLock),
						LockRelationOid((Oid) relid, ShareRowExclusiveLock), 0)
					 : 0));
}
SiftStatus sift_r3_th_oid_list_make(void *oids, int i0, void **out_list, SiftErrBuf *err)
{
	*out_list = NULL;
	CF_TRY(err, int n = (int) i0;
	List *l = NIL;
		   for (int k = 0; k < n; k++)
			l = lappend_oid(l, ((const Oid *) oids)[k]);
			(*out_list = (void *) l));
}
SiftStatus sift_r3_th_open_copy_origin(void *p0, void *index, uint32 origin, void **orig_out, SiftErrBuf *err) { *orig_out = NULL;
	CF_TRY(err, Relation heap = p0, idx = index, o = OidIsValid((Oid) origin) && (Oid) origin != RelationGetRelid(idx) ? try_relation_open((Oid) origin, AccessShareLock) : NULL;
	if (o) {
	Form_pg_index a = idx->rd_index, b = o->rd_index;
	if (o->rd_rel->relkind == RELKIND_INDEX && o->rd_rel->relam == idx->rd_rel->relam &&
		b->indrelid == RelationGetRelid(heap) && b->indnatts == a->indnatts && b->indnkeyatts == a->indnkeyatts &&
		b->indisunique == a->indisunique &&
		memcmp(b->indkey.values, a->indkey.values, a->indnatts * sizeof(int16)) == 0 &&
		memcmp(o->rd_opfamily, idx->rd_opfamily, a->indnkeyatts * sizeof(Oid)) == 0 &&
		memcmp(o->rd_indcollation, idx->rd_indcollation, a->indnkeyatts * sizeof(Oid)) == 0 &&
		equal(RelationGetIndexExpressions(o), RelationGetIndexExpressions(idx)) &&
		equal(RelationGetIndexPredicate(o), RelationGetIndexPredicate(idx)))
		*orig_out = o;
	else
	relation_close(o, AccessShareLock);
	});
}
SiftStatus sift_r3_th_subscribed(uint32 relid, bool *out, SiftErrBuf *err) { *out = false;
	CF_TRY(err, Relation volatile rel = NULL;
	SysScanDesc volatile scan = NULL;
	ScanKeyData key;
	PG_TRY();
	{
	rel = table_open(SubscriptionRelRelationId, AccessShareLock);
	ScanKeyInit(&key, Anum_pg_subscription_rel_srrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) relid));
	scan = systable_beginscan(rel, InvalidOid, false, NULL, 1, &key);
	*out = HeapTupleIsValid(systable_getnext(scan));
	}
	PG_FINALLY();
	{
	(void) (scan ? (systable_endscan(scan), 0) : 0, rel ? (table_close(rel, AccessShareLock), 0) : 0);
	}
	PG_END_TRY());
}
bool sift_cm_writer_lock(uint64 oid) { return CheckRelationOidLockedByMe((Oid) oid, RowExclusiveLock, false); }
SiftStatus sift_cm_names_am_name(uint64 info, void **result_out, SiftErrBuf *eb) {
	CF_TRY(eb, HeapTuple amtp = SearchSysCache1(AMOID, ObjectIdGetDatum((Oid) info));
		   (*result_out = HeapTupleIsValid(amtp) ? pstrdup(NameStr(((Form_pg_am) GETSTRUCT(amtp))->amname)) : NULL),
		   (HeapTupleIsValid(amtp) ? (ReleaseSysCache(amtp), 0) : 0));
}
SiftStatus sift_cm_names_append_option(void *p1, void *text, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, *result_out = lappend(*result_out, makeDefElem(pstrdup(p1), (Node *) makeString(text), -1))); }
SiftStatus sift_cm_names_before_ddl(void *fcinfo, uint64 *out_u0, void **out_p1, void **out_p2, SiftErrBuf *eb) {
	CF_TRY(eb, FunctionCallInfo fc = fcinfo;
	if (!CALLED_AS_EVENT_TRIGGER(fc))
	ereport(ERROR, (errcode(ERRCODE_E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED), errmsg("not fired by the event trigger manager")));
	Node *stmt = ((EventTriggerData *) fc->context)->parsetree;
	if (IsA(stmt, AlterTableStmt) && castNode(AlterTableStmt, stmt)->objtype == OBJECT_TABLE)
	sift_check_alter_table_deps(stmt, RangeVarGetRelid(castNode(AlterTableStmt, stmt)->relation, NoLock, true), AlterTableGetLockLevel(castNode(AlterTableStmt, stmt)->cmds));
	RangeVar *rv = IsA(stmt, AlterObjectSchemaStmt) && (((AlterObjectSchemaStmt *) stmt)->objectType == OBJECT_TABLE || ((AlterObjectSchemaStmt *) stmt)->objectType == OBJECT_MATVIEW) ? ((AlterObjectSchemaStmt *) stmt)->relation : NULL;
	Oid relid = rv ? RangeVarGetRelid(rv, NoLock, true) : InvalidOid;
	*out_u0 = relid;
	if (OidIsValid(relid))
	(*out_p1 = sift_namespace_name(get_rel_namespace(relid))), (*out_p2 = sift_rel_name(relid)));
}
SiftStatus sift_cm_names_capture_identity(void *heap, void *p1, bool *out_b0, uint64 *out_u0, uint64 *out_u1, SiftErrBuf *eb) {
	CF_TRY(eb, uint32 bh = 0;
	uint32 sh = 0;
		   ((*out_b0 = sift_derived_capture_identity(heap, p1, &bh, &sh)), (*out_u0 = bh), (*out_u1 = sh)));
}
SiftStatus sift_cm_names_catalog_exists(void *p0, bool *result_out, SiftErrBuf *eb) {
	CF_TRY(eb, Oid schema = get_namespace_oid("sift", true);
		   (*result_out = OidIsValid(schema) && OidIsValid(get_relname_relid(p0, schema))));
}
SiftStatus sift_cm_names_change_info(void *p0, uint64 u0, int64 *out_i0, void **out_p1, void **out_p2, void **out_p3, uint64 *out_u1, SiftErrBuf *eb) {
	CF_TRY(eb, Node *stmt = p0;
	Oid relid = (Oid) u0;
	RenameStmt *rs = IsA(stmt, RenameStmt) ? (RenameStmt *) stmt : NULL;
	AlterObjectSchemaStmt *as = IsA(stmt, AlterObjectSchemaStmt) ? (AlterObjectSchemaStmt *) stmt : NULL;
	(*out_i0 = 0), (OidIsValid(relid) ? (*out_p1 = sift_namespace_name(get_rel_namespace(relid))) : NULL);
	if (rs && (rs->renameType == OBJECT_SCHEMA || rs->renameType == OBJECT_COLUMN))
	(*out_i0 = rs->renameType == OBJECT_SCHEMA ? 1 : 2), (*out_p2 = rs->subname), (*out_p3 = rs->newname);
	else if (rs && (rs->renameType == OBJECT_TABLE || rs->renameType == OBJECT_MATVIEW || rs->renameType == OBJECT_INDEX))
	(*out_i0 = rs->renameType == OBJECT_INDEX ? 4 : 3), (*out_u1 = rs->renameType == OBJECT_INDEX && OidIsValid(relid) ? IndexGetRelation(relid, false) : InvalidOid), (*out_p2 = rs->relation->relname), (*out_p3 = rs->newname);
	else if (as && (as->objectType == OBJECT_TABLE || as->objectType == OBJECT_MATVIEW))
	(*out_i0 = 5), (*out_p3 = as->newschema));
}
SiftStatus sift_cm_names_check_rename(void *p0, void *sift_rs_names_set_following, void *sift_rs_col_names_follow_ddl, void *sift_rs_names_before_clear, SiftErrBuf *eb) {
	CF_TRY(
		eb, Node *stmt = p0; if (IsA(stmt, RenameStmt) || IsA(stmt, AlterObjectSchemaStmt)) {
			SIFT_INVARIANT(SPI_connect() == SPI_OK_CONNECT, "sift: SPI_connect failed");
			((void (*)(bool)) sift_rs_names_set_following)(true);
			PG_TRY();
			{
				CF_CALL(NULL,
						((SiftStatus (*)(void *, SiftErrBuf *)) sift_rs_col_names_follow_ddl)(stmt, &_sift_eb));
			}
			PG_FINALLY();
			{
				((void (*)(bool)) sift_rs_names_set_following)(false),
					((void (*)(void)) sift_rs_names_before_clear)();
			}
			PG_END_TRY();
			SPI_finish();
		});
}
SiftStatus sift_cm_names_namespace(uint64 host, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, *result_out = sift_namespace_name(get_rel_namespace((Oid) host))); }
SiftStatus sift_cm_names_parse_options(void *p0, void *from, void *to, uint64 *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, FunctionCallInfo fcinfo = p0;
	ArrayType *a = PG_GETARG_ARRAYTYPE_P(0);
	Datum * elems;
	bool *nulls;
		   int n;
		   deconstruct_array_builtin(a, TEXTOID, &elems, &nulls, &n);
		   for (int i = 0; i < n; i++) if (!nulls[i]) elems[i] =
			   CStringGetTextDatum(sift_names_rewrite_expr(TextDatumGetCString(elems[i]), from, to));
		   *result_out = PointerGetDatum(construct_md_array(elems, nulls, ARR_NDIM(a), ARR_DIMS(a), ARR_LBOUND(a),
															TEXTOID, -1, false, TYPALIGN_INT)));
}
SiftStatus sift_cm_names_positions(uint64 indexoid, int64 attno, void *p0, void **out_p1, int64 *out_i1, SiftErrBuf *eb) {
	CF_TRY(eb, Oid ioid = (Oid) indexoid;
	HeapTuple tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(ioid));
	SIFT_INVARIANT(HeapTupleIsValid(tp), "sift: cache lookup failed for index %u", ioid);
	Form_pg_index ix = (Form_pg_index) GETSTRUCT(tp);
	int *pa = palloc(Max(ix->indnatts, 1) * sizeof(int)), np = 0;
	for (int pos = 0; pos < ix->indnatts; pos++)
	if (ix->indkey.values[pos] == (AttrNumber) attno && strcmp(get_attname(ioid, pos + 1, false), p0) != 0)
	pa[np++] = pos;
	ReleaseSysCache(tp), (*out_p1 = pa), (*out_i1 = np));
}
SiftStatus sift_cm_names_qualified_names(void *ch, void *p1, void *p2, void *p3, void **out_p4, void **out_p5, SiftErrBuf *eb) {
	CF_TRY(eb, (((*out_p4 = quote_qualified_identifier(ch, p1)), (*out_p5 = quote_qualified_identifier(p2, p3)))));
}
SiftStatus sift_cm_names_rekey(void *heap, void *p1, uint64 bhash, uint64 shash, SiftErrBuf *eb) { CF_TRY(eb, sift_derived_rekey(heap, p1, (uint32) bhash, (uint32) shash)); }
SiftStatus sift_cm_names_rename_attribute(uint64 indexoid, int64 pos, void *p0, SiftErrBuf *eb) {
	CF_TRY(eb, Relation attrel = table_open(AttributeRelationId, RowExclusiveLock);
	HeapTuple tp = SearchSysCacheCopy2(ATTNUM, ObjectIdGetDatum((Oid) indexoid), Int16GetDatum((int) pos + 1));
	if (!HeapTupleIsValid(tp))
	ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("column %d of relation with OID %u does not exist", (int) pos + 1, (Oid) indexoid)));
	namestrcpy(&((Form_pg_attribute) GETSTRUCT(tp))->attname, p0);
	sift_cat_update(attrel, tp), heap_freetuple(tp), table_close(attrel, RowExclusiveLock), CommandCounterIncrement());
}
SiftStatus sift_cm_names_set_options(void *p0, void *renamed, SiftErrBuf *eb) { CF_TRY(eb, sift_col_set_options(p0, renamed)); }
SiftStatus sift_cm_names_spi_oids(void *sql, void *err_msg, void **out_p2, int64 *out_i0, SiftErrBuf *eb)
{
	CF_TRY(
		eb, SIFT_INVARIANT(SPI_execute(sql, true, 0) == SPI_OK_SELECT, "%s", (const char *) err_msg);
		Oid *rels = SPI_processed > 0 ? palloc((Size) SPI_processed * sizeof(Oid)) : NULL;
		for (uint64 i = 0; i < SPI_processed; i++) {
			bool nl;
			rels[i] = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &nl));
		}((*out_p2 = rels), (*out_i0 = (int64) SPI_processed)));
}
SiftStatus sift_cm_names_suggest_info(void *p0, void *col, int64 *out_i0, uint64 *out_u0, bool *out_b0, SiftErrBuf *eb) {
	CF_TRY(eb, Relation rel = p0;
	Oid relid = RelationGetRelid(rel);
	if (pg_class_aclcheck(relid, GetUserId(), ACL_SELECT) != ACLCHECK_OK)
	aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(rel->rd_rel->relkind), RelationGetRelationName(rel));
	if (check_enable_rls(relid, InvalidOid, false) == RLS_ENABLED)
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("\"%s\" has row-level security", RelationGetRelationName(rel)), errhint("Declare the paths by hand: the documents are not read past a policy.")));
	AttrNumber attno = get_attnum(relid, col);
	*out_i0 = attno;
	if (attno != InvalidAttrNumber) {
	Form_pg_attribute a = TupleDescAttr(RelationGetDescr(rel), attno - 1);
	(*out_u0 = a->atttypid), (*out_b0 = sift_attr_is_virtual(a));
	});
}
SiftStatus sift_cm_names_table_options(void **out_p0, void **out_p1, void **out_p2, int64 *out_i0, SiftErrBuf *eb) {
	CF_TRY(eb, SIFT_INVARIANT(SPI_execute("SELECT rel::pg_catalog.oid, name, value FROM sift.table_option_values WHERE name IN ('connect', 'scope') ORDER BY 1, 2", true, 0) == SPI_OK_SELECT, "%s", "sift: table options failed");
	Oid *rels = SPI_processed > 0 ? palloc((Size) SPI_processed * sizeof(Oid)) : NULL;
	char **names = SPI_processed > 0 ? palloc((Size) SPI_processed * sizeof(char *)) : NULL, **vals = SPI_processed > 0 ? palloc((Size) SPI_processed * sizeof(char *)) : NULL;
	for (uint64 i = 0; i < SPI_processed; i++) {
	bool nl;
	rels[i] = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &nl));
	(names[i] = SPI_getvalue(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 2)), (vals[i] = SPI_getvalue(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 3));
	}
	((*out_p0 = rels), (*out_p1 = names), (*out_p2 = vals), (*out_i0 = (int64) SPI_processed)));
}
SiftStatus sift_cm_names_update_oid_text_text(uint64 relid, void *p1, void *p2, void *sql, SiftErrBuf *eb) {
	CF_TRY(eb, Oid at[3] = {OIDOID, TEXTOID, TEXTOID};
		   Datum vs[3] = {ObjectIdGetDatum((Oid) relid), CStringGetTextDatum(p1), CStringGetTextDatum(p2)};
		   SIFT_INVARIANT(SPI_execute_with_args(sql, 3, at, vs, NULL, false, 0) >= 0,
						  "sift: the update of a name failed"));
}
SiftStatus sift_cm_names_update_text_oid_text(void *p1, uint64 relid, void *p2, void *sql, SiftErrBuf *eb) {
	CF_TRY(eb, Oid at[3] = {TEXTOID, OIDOID, TEXTOID};
		   Datum vs[3] = {CStringGetTextDatum(p1), ObjectIdGetDatum((Oid) relid), CStringGetTextDatum(p2)};
		   SIFT_INVARIANT(SPI_execute_with_args(sql, 3, at, vs, NULL, false, 0) >= 0,
						  "sift: the update of a name failed"));
}
SiftStatus sift_cm_names_update_text_text(void *p1, void *p2, void *sql, SiftErrBuf *eb) {
	CF_TRY(eb, Oid at[3] = {TEXTOID, TEXTOID, TEXTOID};
		   Datum vs[3] = {CStringGetTextDatum(p1), CStringGetTextDatum(p2), (Datum) 0}; SIFT_INVARIANT(
			   SPI_execute_with_args(sql, 2, at, vs, NULL, false, 0) >= 0, "sift: the update of a name failed"));
}
const SiftColOptions *sift_col_options(Relation index) {
	static SiftColOptions defaults = {.compact_l0_threshold = -1,
									  .dead_scale_factor = -1,
									  .write_buffer_limit = SIFT_DEFAULT_WRITE_BUFFER_LIMIT,
									  .dead_rewrite_pct = SIFT_COL_DEAD_AUTO,
									  .rollup_on_demand = true,
									  .vacuum_truncate = true,
									  .cluster_advice = true,
									  .dict_lookup = SIFT_COL_DICT_AUTO,
									  .cube_minmax = true,
									  .key_table = true,
									  .superunit = SIFT_SUPER_DEFAULT_FAN};
	if (index->rd_options && index->rd_rel->relam == sift_catalog()->col_am)
		return (const SiftColOptions *) index->rd_options;
	defaults.write_buffer_limit = (int) sift_limit(write_buffer_kb, SIFT_DEFAULT_WRITE_BUFFER_LIMIT);
	return &defaults;
}
#ifdef SIFT_HAVE_LZ4
#include <lz4.h>
#define SIFT_LZ4_VER LZ4_versionString()
#else
#define SIFT_LZ4_VER "no"
#endif
#ifdef SIFT_HAVE_ZSTD
#include <zstd.h>
#define SIFT_ZSTD_VER ZSTD_versionString()
#else
#define SIFT_ZSTD_VER "no"
#endif
#ifdef USE_ASSERT_CHECKING
#define SIFT_ASSERTS_STR "on"
#else
#define SIFT_ASSERTS_STR "off"
#endif
SiftStatus bm25a_leaf_funcs(int op, Bm25aCall *a, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		if (op == 0) {
			FunctionCallInfo fc = a->p[0];
			Bm25aFuncArgs *o = a->p[1];
			*o = (Bm25aFuncArgs){.nargs = fc->nargs,
								 .arg0_type = get_fn_expr_argtype(fc->flinfo, 0),
								 .collation = fc->fncollation,
								 .fn_mcxt = fc->flinfo->fn_mcxt,
								 .fn_extra = fc->flinfo->fn_extra,
								 .rsinfo = fc->resultinfo,
								 .arg0_is_const = fc->flinfo->fn_expr && IsA(fc->flinfo->fn_expr, FuncExpr) &&
												  list_length(((FuncExpr *) fc->flinfo->fn_expr)->args) >= 1 &&
												  IsA(linitial(((FuncExpr *) fc->flinfo->fn_expr)->args), Const)};
			for (int i = 0; i < Min(fc->nargs, 6); i++) {
				o->isnull[i] = fc->args[i].isnull;
				o->vals[i] = fc->args[i].value;
			}
		} else if (op == 1)
			((FunctionCallInfo) a->p[0])->flinfo->fn_extra = a->p[1];
		else if (op == 10) {
			TypeCacheEntry *tc = lookup_type_cache((Oid) a->u[0], TYPECACHE_EQ_OPR_FINFO);
			if (!OidIsValid(tc->eq_opr))
				ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("could not identify an equality operator for type %s", format_type_be((Oid) a->u[0]))));
			a->b[0] = DatumGetBool(FunctionCall2Coll(&tc->eq_opr_finfo, (Oid) a->u[1], (Datum) a->u[2], (Datum) a->u[3]));
		} else if (op == 11) {
			const SiftCatalog *cat = sift_catalog();
			Oid fid = (Oid) a->u[0];
			List *args = a->p[0];
			const Query *q = a->p[1];
			a->i[0] = 0;
			if (fid == cat->score_func || fid == cat->max_score_func) {
				const Var *v = linitial(args);
				const RangeTblRef *only = (q && q->jointree && q->jointree->quals && list_length(q->jointree->fromlist) == 1 && IsA(v, Var) && v->varlevelsup == 0 && v->varattno == SelfItemPointerAttributeNumber) ? linitial(q->jointree->fromlist) : NULL;
				const RangeTblEntry *rte = (only && IsA(only, RangeTblRef) && only->rtindex == (int) v->varno && v->varno >= 1 && v->varno <= (Index) list_length(q->rtable)) ? rt_fetch(v->varno, q->rtable) : NULL;
				if (rte && rte->rtekind == RTE_RELATION && rte->tablesample == NULL)
					*a = (Bm25aCall) {.p = {0, 0, q->jointree->quals}, .u = {rte->relid, cat->match_func, cat->match_idx_func}, .i = {1, v->varno}, .b = {rte->inh, fid == cat->max_score_func}};
			} else {
				const Const *qc = list_length(args) >= 2 ? lsecond(args) : NULL, *ic = fid == cat->match_idx_func && list_length(args) == 3 ? lthird(args) : NULL;
				if ((fid == cat->match_func || ic != NULL) && qc && IsA(qc, Const) && qc->consttype == TEXTOID && (!ic || (IsA(ic, Const) && !ic->constisnull && ic->consttype == OIDOID)) && !IsInParallelMode())
					*a = (Bm25aCall) {.u = {qc->constisnull ? 0 : (uint64) qc->constvalue, ic ? DatumGetObjectId(ic->constvalue) : InvalidOid}, .i = {2}, .b = {qc->constisnull}};
			}
		} else if (op == 24) {
			Node *n = a->p[0];
			bool is_and = IsA(n, BoolExpr) && ((BoolExpr *) n)->boolop == AND_EXPR;
			*a = (is_and || IsA(n, List))
					 ? (Bm25aCall){.p = {n, is_and ? ((BoolExpr *) n)->args : (List *) n}, .i = {1}}
				 : IsA(n, OpExpr)
					 ? (Bm25aCall){.p = {n, ((OpExpr *) n)->args}, .u = {((OpExpr *) n)->opfuncid}, .i = {2, 1}}
				 : IsA(n, FuncExpr)
					 ? (Bm25aCall){.p = {n, ((FuncExpr *) n)->args}, .u = {((FuncExpr *) n)->funcid}, .i = {2, 0}}
					 : (Bm25aCall){.i = {0}};
		} else if (op == 25)
			a->u[0] = list_nth_oid(a->p[0], (int) a->i[0]);
		else if (op == 12) {
			RelOptInfo *rel = a->p[1];
			int n = 0;
			a->f[0] = rel->tuples;
			if (rel->rtekind == RTE_RELATION && planner_rt_fetch(rel->relid, (PlannerInfo *) a->p[0])->securityQuals == NIL && !rel_secured(a->p[0], rel)) {
				SIFT_LINEAR_WALK(walk, list_length(rel->indexlist));
				foreach_node(IndexOptInfo, ii, rel->indexlist) {
					SIFT_WALK_STEP(walk);
					if (ii->indpred == NIL && !ii->hypothetical && sift_index_matches_key(ii, a->p[2]) && n < (int) a->i[0])
						((Oid *) a->p[3])[n++] = ii->indexoid;
				}
			}
			a->i[1] = n;
		} else if (op == 13) {
			VariableStatData *vd = palloc0(sizeof(VariableStatData));
			Node *other = NULL;
			bool left = false, ok = get_restriction_variable(a->p[0], a->p[1], (int) a->i[0], vd, &other, &left);
			*a = (Bm25aCall){
				.p = {0, 0,
					  (ok && left && vd->rel && IsA(other, Const) && !((Const *) other)->constisnull) ? vd->rel
																									  : NULL,
					  (ok && left && vd->rel && IsA(other, Const) && !((Const *) other)->constisnull) ? vd->var
																									  : NULL,
					  (ok && left && vd->rel && IsA(other, Const) && !((Const *) other)->constisnull)
						  ? DatumGetTextPP(((Const *) other)->constvalue)
						  : NULL,
					  vd},
				.b = {ok}};
		} else if (op == 14 && a->p[0]) {
			ReleaseVariableStats(*(VariableStatData *) a->p[0]);
			pfree(a->p[0]);
		} else if (op == 15) {
			Node *req = a->p[0];
			const SiftCatalog *cat = sift_catalog();
			if (IsA(req, SupportRequestSimplify)) {
				SupportRequestSimplify *r = (SupportRequestSimplify *) req;
				*(Bm25aSupportInfo *) a->p[1] =
					(Bm25aSupportInfo){.kind = 1,
									   .funcid = r->fcall->funcid,
									   .is_match_func = r->fcall->funcid == cat->match_func,
									   .has_root = r->root != NULL,
									   .root = r->root,
									   .arg0 = list_length(r->fcall->args) >= 1 ? linitial(r->fcall->args) : NULL};
			} else if (IsA(req, SupportRequestIndexCondition)) {
				SupportRequestIndexCondition *r = (SupportRequestIndexCondition *) req;
				List *args = ((FuncExpr *) r->node)->args;
				bool c2 = list_length(args) >= 3 && IsA(lthird(args), Const);
				*(Bm25aSupportInfo *) a->p[1] = (Bm25aSupportInfo){
					.kind = 2,
					.funcid = r->funcid,
					.is_match_func = r->funcid == cat->match_func,
					.is_match_idx_func = r->funcid == cat->match_idx_func,
					.idx_matches_am_single =
						r->index->relam == cat->am && r->index->nkeycolumns == 1 && r->indexarg == 0,
					.idx_oid = r->index->indexoid,
					.idx_collation = r->indexcollation,
					.arg2_is_const = c2,
					.arg2_oid = c2 ? DatumGetObjectId(((Const *) lthird(args))->constvalue) : InvalidOid};
			} else if (IsA(req, SupportRequestSelectivity)) {
				SupportRequestSelectivity *r = (SupportRequestSelectivity *) req;
				Node *q = list_length(r->args) >= 2 ? lsecond(r->args) : NULL, *i3 = list_length(r->args) >= 3 ? lthird(r->args) : NULL;
				bool c2 = i3 && IsA(i3, Const);
				*(Bm25aSupportInfo *) a->p[1] =
					(Bm25aSupportInfo){.kind = 3,
									   .funcid = r->funcid,
									   .is_match_idx_func = r->funcid == cat->match_idx_func,
									   .is_join = r->is_join,
									   .root = r->root,
									   .var_relid = r->varRelid,
									   .arg1_is_nonnull_const = q && IsA(q, Const) && !((Const *) q)->constisnull,
									   .arg2_is_const = c2,
									   .arg2_oid = c2 ? DatumGetObjectId(((Const *) i3)->constvalue) : InvalidOid};
			} else
				memset(a->p[1], 0, sizeof(Bm25aSupportInfo));
		} else if (op == 16) {
			PlannerInfo *root = a->p[0];
			int relid;
			a->b[0] = bms_get_singleton_member(pull_varnos(root, a->p[1]), &relid) && rt_fetch(relid, root->parse->rtable)->rtekind == RTE_RELATION;
			if (a->b[0])
				*a = (Bm25aCall) {.u = {rt_fetch(relid, root->parse->rtable)->relid, sift_catalog()->am}, .i = {relid}, .b = {true}};
		} else if (op == 17) {
			SupportRequestSimplify *r = a->p[0];
			*a = (Bm25aCall) {.p = {r, r->fcall->args}, .u = {sift_catalog()->match_idx_func, r->fcall->inputcollid}};
		} else if (op == 18) {
			SupportRequestIndexCondition *r = a->p[0];
			List *args = ((FuncExpr *) r->node)->args;
			r->lossy = false;
			*a = (Bm25aCall) {.p = {r, linitial(args), lsecond(args)}, .u = {sift_catalog()->match_op, r->indexcollation}};
		} else if (op == 19) {
			SupportRequestSelectivity *r = a->p[0];
			VariableStatData *vd = palloc0(sizeof(VariableStatData));
			examine_variable(r->root, linitial(r->args), r->varRelid, vd);
			*a = (Bm25aCall) {.p = {r, vd->rel, vd->var, DatumGetTextPP(((Const *) lsecond(r->args))->constvalue), vd}};
		} else if (op == 20)
			((SupportRequestSelectivity *) a->p[0])->selectivity = a->f[0];
		else if (op == 21) {
			ReturnSetInfo *rs = (ReturnSetInfo *) ((FunctionCallInfo) a->p[0])->resultinfo;
			InitMaterializedSRF(a->p[0], 0);
			*a = (Bm25aCall) {.p = {a->p[0], rs->setResult, rs->setDesc, (void *) SIFT_MODULE_VERSION, (void *) PG_VERSION, (void *) SIFT_LZ4_VER, (void *) SIFT_ZSTD_VER, (void *) SIFT_ASSERTS_STR}};
		} else if (op == 22) {
			int n = 0;
			List *indexes = RelationGetIndexList((Relation) a->p[0]);
			SIFT_LINEAR_WALK(walk, list_length(indexes));
			foreach_oid(oid, indexes) {
				SIFT_WALK_STEP(walk);
				if (n < (int) a->i[0])
					((Oid *) a->p[1])[n++] = oid;
			}
			a->i[1] = n;
		} else if (op == 23) {
			Relation idx = a->p[0];
			for (int k = 0; k < idx->rd_index->indnkeyatts; k++)
				((int *) a->p[1])[k] = idx->rd_index->indkey.values[k];
			a->p[2] = RelationGetIndexExpressions(idx);
		}
	} SIFT_HOST_CATCH();
	return st;
}
