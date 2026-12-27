#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/pg/relcache.h"
#include "bm25/ffi.h"
#include "access/visibilitymap.h"
#include "catalog/pg_am.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_subscription_rel.h"
#include "catalog/pg_trigger.h"
#include "col/am/ffi.h"
#include "col/f1/ffi.h"
#include "col/f2/lookup/deps.h"
#include "col/ffi.h"
#include "commands/event_trigger.h"
#include "commands/extension.h"
#include "commands/tablecmds.h"
#include "core/ffi.h"
#include "core/scan_types.h"
#include "core/maint/ffi.h"
#include "core/sql/inspect_ops.h"
#include "executor/spi.h"
#include "parser/parse_clause.h"
#include "parser/parse_collate.h"
#include "parser/parse_relation.h"
#include "table/f2/ffi.h"
#include "table/utility/ffi.h"
#include "tcop/pquery.h"
#include "utils/typcache.h"
#include "utils/rls.h"
#include "utils/varlena.h"
#define J_OF(idx) (sift_col_ops(idx)->journal)

void sift_cm_reset_workers(void) {
#ifdef SIFT_TESTING
	sift_test_col_workers = 0;
#endif
}
SiftStatus
sift_r3_ixscan_vm_all_visible(void *p0, uint32 blk, bool *vis_out, SiftErrBuf *err)
{
	*vis_out = false;
	CF_TRY(err, SiftIxScan *s = p0;
	(*vis_out = VM_ALL_VISIBLE(s->rel, (BlockNumber) blk, &s->vmbuf)));
}
SiftStatus
sift_cm_alter_check(void *p0, void *p1, uint64 before, SiftErrBuf *eb)
{
	CF_TRY(eb, const SiftColFormatOps *ops = p0;
	ops->alter_check(p1, (Datum) before));
}
SiftStatus
sift_r3_col_ambeginscan_run_try(void *index, int nkeys, int norderbys, uint32 quar_flag, void **out,
								SiftErrBuf *err)
{
	CF_TRY(err, ((sift_index_quarantined(index) ? (sift_quarantine_net(index, (uint32) quar_flag), 0) : 0),
				 (*out = sift_col_ops(index)->ambeginscan(index, (int) nkeys, (int) norderbys))));
}
SiftStatus
sift_r3_col_ambuild_run_try(void *p0, void *heap, void *p2, void *p3, void **out_res, SiftErrBuf *err)
{
	CF_TRY(err, const SiftColFormatOps *ops = p0;
	IndexInfo *info = p3;
		   if (info->ii_Concurrent && ops->major == SIFT_FORMAT_MAJOR && OidIsValid(sift_col_ric_origin(p2)))
			   ereport(NOTICE, (errmsg("sift_col index \"%s\" will stay in Format 1", sift_col_final_name(p2))));
		   (*out_res = ops->ambuild(heap, p2, info)),
		   sift_tbl_track_reindex_build(RelationGetRelid((Relation) p2), info->ii_Concurrent));
}
SiftStatus
sift_r3_col_ambuildempty_run_try(void *p0, void *index, SiftErrBuf *err)
{
	CF_TRY(err, const SiftColFormatOps *ops = p0;
	ops->ambuildempty(index));
}
SiftStatus sift_r3_col_ambulkdelete_run_try(void *info, void *stats, void *cb, void *cb_state, void **out, SiftErrBuf *err) { CF_TRY(err, (*out = sift_col_ops(((IndexVacuumInfo *) info)->index)->ambulkdelete(info, stats, cb, cb_state))); }
SiftStatus sift_r3_col_amcanreturn_run_try(void *index, int attno, bool *out, SiftErrBuf *err) { CF_TRY(err, (*out = !sift_index_quarantined(index) && sift_col_ops(index)->amcanreturn(index, (int) attno))); }
SiftStatus
sift_r3_col_ops_check_build_try(void *p0, void *heap, void *index, SiftErrBuf *err)
{
	CF_TRY(err, const SiftColFormatOps *ops = p0;
		   (ops->check_build_features ? (ops->check_build_features(heap, index), 0) : 0));
}
SiftStatus sift_r3_col_default_opclass_present_try(bool *out, SiftErrBuf *err) { CF_TRY(err, (*out = OidIsValid(GetDefaultOpClass(ANYELEMENTOID, get_index_am_oid("sift_col", true))))); }
SiftStatus
sift_cm_derived_leaves(void *p0, void *p1, void *r_ptr, void *defs, int64 i1, int64 *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, const SiftColFormatOps *ops = p0;
		   (*result_out = ops->derived_leaves ? ops->derived_leaves(p1, r_ptr, defs, (int) i1, (int) *result_out)
											  : (int) i1));
}
SiftStatus sift_cm_estimate_cost(void *p1, void *startup, void *total, void *selectivity, void *correlation, uint64 u0, void *root, double loop_count, SiftErrBuf *eb) {
	CF_TRY(eb, IndexPath *path = p1;
	Relation idx = index_open(path->indexinfo->indexoid, AccessShareLock);
	bool q = sift_quarantine_cost(idx, path->indexinfo->pages, startup, total, selectivity, correlation, (double *) (uintptr_t) u0);
	const SiftColFormatOps *iops = q ? NULL : sift_col_ops(idx);
	index_close(idx, NoLock);
	if (!q)
	(void) (iops->amcostestimate(root, path, loop_count, startup, total, selectivity, correlation, (double *) (uintptr_t) u0), (path->path.pathkeys == NIL ? (*(double *) correlation = 0.0) : 0.0)));
}
SiftStatus
sift_r3_ixscan_fetch_heap(void *p0, bool *found_out, SiftErrBuf *err)
{
	*found_out = false;
	CF_TRY(err, SiftIxScan *s = p0;
	*found_out = false;
		   while (!*found_out && ((*found_out = index_fetch_heap(s->scan, s->slot)) || s->scan->xs_heap_continue))
			);
}
SiftStatus
sift_r3_col_ops_flush_held_try(void *p0, SiftErrBuf *err)
{
	CF_TRY(err, const SiftColFormatOps *ops = p0;
	ops->flush_held());
}
SiftStatus
sift_r3_ixscan_open_and_rescan(void *p0, void *keys, SiftErrBuf *err)
{
	CF_TRY(err, SiftIxScan *s = p0;
		   if (!s->scan)(s->scan = sift_index_beginscan(s->rel, s->ix, s->snap, s->nkeys)),
		   (s->scan->xs_want_itup = s->ios), (s->slot = table_slot_create(s->rel, NULL)),
		   (s->islot = s->ios ? MakeSingleTupleTableSlot(RelationGetDescr(s->rel), &TTSOpsVirtual) : NULL);
		   index_rescan(s->scan, keys, s->nkeys, NULL, 0));
}
SiftStatus
sift_r3_ixscan_index_row(void *p0, uint32 blk, void **slot_out, SiftErrBuf *err)
{
	*slot_out = NULL;
	CF_TRY(err, SiftIxScan *s = p0;
	TupleTableSlot *slot = s->islot;
		   PredicateLockPage(s->rel, (BlockNumber) blk, s->snap), ExecClearTuple(slot),
		   memset(slot->tts_isnull, true, slot->tts_tupleDescriptor->natts * sizeof(bool));
		   for (int i = 0; i < s->natts; i++) slot->tts_values[s->att[i] - 1] =
			   index_getattr(s->scan->xs_itup, s->pos[i], s->scan->xs_itupdesc, &slot->tts_isnull[s->att[i] - 1]);
		   *slot_out = ExecStoreVirtualTuple(slot));
}
SiftStatus
sift_cm_init_relation(void *p0, void *p1, void *r_ptr, void *defs, void *names, SiftErrBuf *eb)
{
	CF_TRY(eb, const SiftColFormatOps *ops = p0;
	ops->init_rel(p1, r_ptr, defs, names));
}
SiftStatus
sift_r3_col_aminsert_run_try(void *index, void *values, bool *isnull, void *heap_tid, void *heap, int check_unique,
							 bool index_unchanged, void *index_info, bool *out_inserted, SiftErrBuf *err)
{
	CF_TRY(err, (*out_inserted =
					 sift_col_ops(index)->aminsert(index, values, isnull, heap_tid, heap,
												   (IndexUniqueCheck) check_unique, index_unchanged, index_info)));
}
SiftStatus sift_cm_ix_att_pos_pg(void *ix, int64 i0, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = index_can_return(ix, i0))); }
SiftStatus
sift_cm_journal_ready(void *p0, void *parent, void *idx, bool *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, const SiftColFormatOps *ops = p0;
	(*result_out = ops->journal->ready(parent, idx)));
}
SiftStatus
sift_cm_max_leaves(void *p0, int64 *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, const SiftColFormatOps *ops = p0;
	(*result_out = ops->max_leaves()));
}
SiftStatus
sift_r3_ixscan_next_non_ios(void *p0, void **slot_out, SiftErrBuf *err)
{
	*slot_out = NULL;
	CF_TRY(err, SiftIxScan *s = p0;
		   (*slot_out = index_getnext_slot(s->scan, ForwardScanDirection, s->slot) ? s->slot : NULL));
}
SiftStatus
sift_r3_ixscan_next_tid(void *p0, bool *has_tid_out, uint32 *blk_out, SiftErrBuf *err)
{
	*has_tid_out = false;
	*blk_out = UINT32_MAX;
	CF_TRY(err, SiftIxScan *s = p0;
	ItemPointer tid = index_getnext_tid(s->scan, ForwardScanDirection);
		   ((*has_tid_out = tid != NULL), (*blk_out = tid ? ItemPointerGetBlockNumber(tid) : InvalidBlockNumber)));
}
SiftStatus
sift_r3_col_ops_buildphasename_try(void *p0, int64 phase, void **out, SiftErrBuf *err)
{
	CF_TRY(err, const SiftColFormatOps *ops = p0;
	(*out = ops->ambuildphasename(phase)));
}
SiftStatus
sift_cm_proj_quote_ident(bool b0, uint64 source, void *p0, void **result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, (*result_out = (void *) (b0 ? quote_qualified_identifier(sift_namespace_name(get_rel_namespace(
																			sift_rel_must_exist((Oid) source))),
																		sift_rel_name((Oid) source))
										   : quote_identifier(p0))));
}
SiftStatus
sift_cm_reconcile(void *p0, void *p1, SiftErrBuf *eb)
{
	CF_TRY(eb, const SiftColFormatOps *ops = p0;
	ops->track_reconcile(p1));
}
SiftStatus
sift_cm_rekey_layout(void *p0, void *p1, void *s_ptr, uint64 hash, int64 attno, void *from, void *to,
					 bool *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, const SiftColFormatOps *ops = p0;
		   (*result_out = ops->rekey_layout(p1, s_ptr, (uint32) hash, (int) attno, from, to)));
}
SiftStatus sift_r3_require_stats_reader(const char *what, SiftErrBuf *err) { CF_TRY(err, sift_require_stats_reader(what)); }
SiftStatus
sift_r3_ixscan_end_pg(void *p0, SiftErrBuf *err)
{
	CF_TRY(err, SiftIxScan *s = p0; (void) (BufferIsValid(s->vmbuf) ? (ReleaseBuffer(s->vmbuf), 0) : 0,
											s->islot ? (ExecDropSingleTupleTableSlot(s->islot), 0) : 0,
											s->slot ? (ExecDropSingleTupleTableSlot(s->slot), 0) : 0,
											s->scan ? (index_endscan(s->scan), 0) : 0));
}
SiftStatus
sift_r3_ixscan_slot_pair(void *slot, int16 att0, int16 att1, size_t *a, bool *na, size_t *b, bool *nb,
						 SiftErrBuf *err)
{
	CF_TRY(err,
		   ((*a = slot_getattr(slot, (AttrNumber) att0, na)), (*b = slot_getattr(slot, (AttrNumber) att1, nb))));
}
SiftStatus
sift_cm_stored_layout(void *p0, void *p1, bool *out_b0, uint32 *out_u0, uint32 *out_u1, SiftErrBuf *eb)
{
	CF_TRY(eb, const SiftColFormatOps *ops = p0;
	(*out_b0 = ops->stored_layout(p1, out_u0, out_u1)));
}
SiftStatus
sift_cm_take_leaves(void *p0, void *p1, bool *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, const SiftColFormatOps *ops = p0;
	(*result_out = ops->take_leaves && ops->take_leaves(p1)));
}
SiftStatus
sift_cm_track_trigger(void *p0, void *fcinfo, uint64 *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, const SiftColFormatOps *ops = p0;
	(*result_out = ops->track_trigger(fcinfo)));
}
SiftStatus sift_r3_col_amvacuumcleanup_run_try(void *info, void *stats, void **out, SiftErrBuf *err) { CF_TRY(err, (*out = sift_col_ops(((IndexVacuumInfo *) info)->index)->amvacuumcleanup(info, stats))); }
SiftStatus
sift_cm_alter_base(void *p0, void *heap, SiftErrBuf *eb)
{
	CF_TRY(eb, SiftListLookupSource lk = sift_list_lookup_source(p0);
		   sift_derived_check_base_alter(heap, p0), sift_list_lookup_ddl(&lk));
}
SiftStatus sift_r3_opt_check_alter_gate_try(bool validate, SiftErrBuf *err) { CF_TRY(err, SIFT_TEST_GATE(validate && sift_test_alter_gate, 14)); }
SiftStatus
sift_cm_attribute_expr(bool b0, int64 i1, uint64 aq, int64 i2, uint64 u1, void *idx, void **result_out,
					   SiftErrBuf *eb)
{
	CF_TRY(eb, (*result_out = b0 ? (void *) makeVar(1, (AttrNumber) i1, (Oid) aq, (int32) i2, (Oid) u1, 0)
								 : copyObject(list_nth(RelationGetIndexExpressions(idx), (int) i1))));
}
SiftStatus sift_cm_auto_parents(uint64 u0, void *stmt, void **out_p1, int64 *out_i1, SiftErrBuf *eb) {
	CF_TRY(eb, Oid child = (Oid) u0;
	int cap = 16, n = 0;
	uint64 *arr = NULL;
	Bitmapset *cols = NULL;
	foreach_node(IndexElem, elem, ((IndexStmt *) stmt)->indexParams) {
	AttrNumber a = elem->name ? get_attnum(child, elem->name) : InvalidAttrNumber;
	if (a > 0 && sift_conn_integer_type(get_atttype(child, a)))
	cols = bms_add_member(cols, a);
	}
	if (cols) {
	Relation cat;
	SysScanDesc scan = sift_host_oid_scan_begin(ConstraintRelationId, ConstraintRelidTypidNameIndexId, Anum_pg_constraint_conrelid, child, &cat);
	HeapTuple tup;
	while (HeapTupleIsValid(tup = systable_getnext(scan))) {
	Form_pg_constraint fk = (Form_pg_constraint) GETSTRUCT(tup);
	int nf;
	AttrNumber from[INDEX_MAX_KEYS], to[INDEX_MAX_KEYS];
	if (fk->contype == CONSTRAINT_FOREIGN && fk->convalidated && fk->confrelid != child) {
	DeconstructFkConstraintRow(tup, &nf, from, to, NULL, NULL, NULL, NULL, NULL);
	if (nf == 1 && bms_is_member(from[0], cols) && sift_conn_integer_type(get_atttype(fk->confrelid, to[0])))
	(arr = !arr ? palloc(cap * sizeof(uint64)) : n >= cap ? repalloc(arr, (cap *= 2) * sizeof(uint64)) : arr), (arr[n++] = ((uint64) fk->confrelid << 16) | (uint16) to[0]);
	}
	}
	systable_endscan(scan), table_close(cat, AccessShareLock), bms_free(cols);
	}
	(*out_p1 = arr), (*out_i1 = n));
}
SiftStatus sift_cm_base_type(uint64 aq, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = getBaseType((Oid) aq))); }
SiftStatus
sift_r3_lock_build_option_try(void *stmt, const char *name, void **out, SiftErrBuf *err)
{
	CF_TRY(err, const char *val = "";
		   foreach_node(DefElem, opt, ((const IndexStmt *) stmt)->options) if (!opt->defnamespace &&
																			   strcmp(opt->defname, name) == 0 &&
																			   opt->arg) val = defGetString(opt);
		   *out = (void *) val);
}
SiftStatus
sift_cm_check_acl(uint64 u0, bool sift_rs_col_sql_requires_maintain, SiftErrBuf *eb)
{
	CF_TRY(
		eb, SiftApiAm am;
		Oid relid = (Oid) u0;
		if (get_rel_relkind(relid) != '\0' && sift_api_am_by_oid(get_rel_relam(relid), &am))(void)(
			sift_rs_col_sql_requires_maintain ? (sift_check_maintain(relid), 0) : (sift_check_inspect(relid), 0)));
}
SiftStatus
sift_r3_lock_child_relid_try(void *stmt, int mode, uint32 *out_oid, SiftErrBuf *err)
{
	CF_TRY(err, (*out_oid = RangeVarGetRelidExtended(((IndexStmt *) stmt)->relation, (LOCKMODE) mode,
													 RVR_MISSING_OK, RangeVarCallbackOwnsRelation, NULL)));
}
SiftStatus sift_cm_close_relation(void *oc, SiftErrBuf *eb) { CF_TRY(eb, RelationClose(oc)); }
SiftStatus
sift_cm_compare_key(void *func, void *arg, int64 attno, void *key, int64 len, int64 *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, (*result_out =
					((int (*)(const void *, int, const char *, int)) func)(arg, (int) attno, key, (int) len)));
}
SiftStatus sift_r3_conn_specs_try(void *index, void **out_specs, SiftErrBuf *err) { CF_TRY(err, (*out_specs = sift_conn_specs(index))); }
SiftStatus sift_cm_connection_text(void *p0, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = (void *) sift_conn_text(p0))); }
SiftStatus sift_r3_pred_date_midnight_try(Oid type, DateADT day, int64 *ts, SiftErrBuf *eb) {
	CF_TRY(eb, int overflow = 0;
		*ts = type == TIMESTAMPOID ? sift_date_to_ts(day, &overflow) : sift_date_to_tz(day, &overflow));
}
SiftStatus sift_r3_pred_ts_to_tz_try(Datum value, int64 *tz, int *overflow, SiftErrBuf *eb) {
	CF_TRY(eb, *overflow = 0;
	*tz = sift_ts_to_tz((Timestamp) value, overflow));
}
SiftStatus
sift_cm_derived_am(uint64 indexoid, uint64 *out_u1, bool *out_b0, SiftErrBuf *eb)
{
	CF_TRY(eb, Oid am = sift_relid_relam((Oid) indexoid);
	((*out_u1 = am), (*out_b0 = sift_am_oid_is_derived(am))));
}
SiftStatus sift_r3_pred_coll_deterministic_try(uint32 collid, bool *out_det, SiftErrBuf *err) { CF_TRY(err, (*out_det = get_collation_isdeterministic((Oid) collid))); }
SiftStatus
sift_r3_pred_eq_info_try(void *eq, uint32 *out_collid, uint32 *out_basetype, int32 *out_typmod, size_t *out_val,
						 SiftErrBuf *err)
{
	CF_TRY(err, const Const *k = lsecond(((const OpExpr *) eq)->args);
		   ((*out_collid = ((const OpExpr *) eq)->inputcollid), (*out_basetype = getBaseType(k->consttype)),
			(*out_typmod = k->consttypmod), (*out_val = k->constvalue)));
}
SiftStatus sift_r3_opt_expand_key_order_try(void **op, void *p1, int i1, bool autochosen, SiftErrBuf *err) { CF_TRY(err, SiftColOptions *o = *op;
	const SiftKeyOrderItem *items = p1;
	int n = (int) i1;
	size_t base = VARSIZE(o), need = 0;
	for (int i = 0; i < n; i++)
	need += strlen(items[i].name) + 1;
	o = repalloc(o, base + need + 1);
	char *dst = (char *) o + base;
	o->ko_n = n;
	for (int i = 0; i < n; i++)
	(o->ko_name[i] = dst - (char *) o), (o->ko_flags[i] = items[i].flags), (dst += sprintf(dst, "%s", items[i].name) + 1), pfree(items[i].name);
	sift_rs_col_expand_ko_offsets(o->ko_name, n, autochosen, &o->ko_lead, &o->ko_last, &o->ko_group, &o->ko_key), (o->ko_auto = autochosen), SET_VARSIZE(o, dst - (char *) o), (*op = o));
}
SiftStatus sift_cm_file_view(void *idx, void *p1, void **result_out, SiftErrBuf *eb) {
	CF_TRY(eb, Relation v = idx;
	Size osz = v->rd_options ? VARSIZE(v->rd_options) : 0;
		   Relation nv = memcpy(palloc(MAXALIGN(sizeof(RelationData)) + osz), v, sizeof(RelationData));
		   (nv->rd_options =
				osz > 0 ? memcpy((char *) nv + MAXALIGN(sizeof(RelationData)), v->rd_options, osz) : NULL),
		   (nv->rd_locator = *(const RelFileLocator *) p1), (nv->rd_refcnt = 0), (nv->rd_smgr = NULL),
		   sift_pg_set_relation_cache(nv, NULL), (nv->pgstat_enabled = false), (nv->pgstat_info = NULL),
		   (nv->rd_indexcxt =
				AllocSetContextCreate(CurrentMemoryContext, "sift_col replaced file", ALLOCSET_SMALL_SIZES)),
		   (*result_out = nv));
}
SiftStatus
sift_cm_foreign_key(void *heap, int64 attno, bool *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, *result_out = false;
		   foreach_ptr(ForeignKeyCacheInfo, fk, RelationGetFKeyList(heap)) for (int i = 0; i < fk->nkeys;
																				i++) *result_out |=
		   fk->conkey[i] == (AttrNumber) attno);
}
SiftStatus sift_cm_foreign_probe(SiftErrBuf *eb) { CF_TRY(eb, SIFT_NOTE_FOREIGN_PROBE()); }
SiftStatus
sift_cm_free_view(void *p0, SiftErrBuf *eb)
{
	CF_TRY(eb, Relation v = p0;
	RelationCloseSmgr(v), sift_cache_delete_context(v->rd_indexcxt), pfree(v));
}
SiftStatus sift_cm_get_relation(uint64 child, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = RelationIdGetRelation((Oid) child))); }
SiftStatus sift_r3_lock_db_has_extension_try(bool *out, SiftErrBuf *err) { CF_TRY(err, (*out = sift_db_has_extension())); }
SiftStatus sift_cm_has_predicate(void *p0, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = RelationGetIndexPredicate(p0) != NIL)); }
SiftStatus sift_cm_index_column(void *idx, int64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = sift_conn_index_column(idx, (AttrNumber) *result_out))); }
SiftStatus sift_r3_conn_jrnl_inserted_rows_try(void *heap, void *index, void *from, uint64 *out_rows, SiftErrBuf *err) { CF_TRY(err, (*out_rows = J_OF(index)->inserted_rows(heap, index, from))); }
SiftStatus sift_cm_invalidate(void *p0, SiftErrBuf *eb) { CF_TRY(eb, CacheInvalidateRelcache(p0)); }
SiftStatus sift_cm_is_table(void *rel, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = sift_tbl_is_table(rel))); }
SiftStatus sift_r3_conn_journal_alter_try(void *heap, void *index, SiftErrBuf *err) { CF_TRY(err, J_OF(index)->alter(heap, index)); }
SiftStatus
sift_cm_journal_changed(void *p1, void *heap, void *stamp, void *snap, uint64 cap, bool heap_rows, void *out_keys,
						int64 *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, (*result_out = (int) J_OF(p1)->changed(heap, p1, stamp, snap, (uint32) cap, heap_rows, out_keys)));
}
SiftStatus sift_r3_conn_jrnl_on_try(void *index, bool *out, SiftErrBuf *err) { CF_TRY(err, (*out = !sift_index_quarantined(index) && J_OF(index)->on(index))); }
SiftStatus
sift_cm_journal_state(uint64 u0, void *idx, bool b0, void *heap, uint64 *out_u1, bool *out_b1, int64 *out_i1,
					  uint64 *out_u2, SiftErrBuf *eb)
{
	CF_TRY(eb, SiftErrCtx ctx;
	const SiftColJournalOps *j = sift_col_ops_of_major((uint16) u0)->journal;
		   uint64 lin = 0, recs = 0;
		   SiftConnStamp st;
		   sift_errctx_push_diagnostic(&ctx, RelationGetRelid((Relation) idx));
		   (void) (b0 ? (*out_u1 = j->fill(idx, heap))
					  : ((*out_b1 = j->state(idx, &lin, &recs)),
						 (*out_i1 = (int) j->take(heap, idx, GetTransactionSnapshot(), &st)), (*out_u1 = lin),
						 (*out_u2 = recs)));
		   sift_errctx_pop(&ctx));
}
SiftStatus sift_r3_conn_jrnl_take_try(void *heap, void *index, void *snap, void *stamp, int *out_why, SiftErrBuf *err) { CF_TRY(err, (*out_why = (int) J_OF(index)->take(heap, index, snap, stamp))); }
SiftStatus sift_r3_conn_jrnl_vouches_try(void *heap, void *index, void *stamp, void *snap, int *out_why, SiftErrBuf *err) { CF_TRY(err, (*out_why = (int) J_OF(index)->vouches(heap, index, stamp, snap))); }
SiftStatus sift_cm_lock(void *parent, int64 SHARE_LOCK, SiftErrBuf *eb) { CF_TRY(eb, LockRelation(parent, (LOCKMODE) SHARE_LOCK)); }
SiftStatus
sift_cm_lock_conflicts(uint64 relid, int64 ROW_EXCLUSIVE_LOCK, void **out_p0, int64 *out_i2, SiftErrBuf *eb)
{
	CF_TRY(eb, LOCKTAG tag;
	int count = 0;
	SET_LOCKTAG_RELATION(tag, MyDatabaseId, (Oid) relid);
		   (*out_p0 = GetLockConflicts(&tag, (LOCKMODE) ROW_EXCLUSIVE_LOCK, &count)), (*out_i2 = count));
}
SiftStatus sift_cm_lock_oid(uint64 relid, int64 SHARE_ROW_EXCLUSIVE_LOCK, SiftErrBuf *eb) { CF_TRY(eb, LockRelationOid((Oid) relid, (LOCKMODE) SHARE_ROW_EXCLUSIVE_LOCK)); }
SiftStatus sift_r3_lock_log_waiting_try(uint32 relid, int count, const char *detail, SiftErrBuf *err) { CF_TRY(err, ereport(LOG, (errmsg("waiting for %d active writer(s) on %s: %s", (int) count, sift_rel_label((Oid) relid), (const char *) detail)))); }
extern SiftStatus sift_cm_diagnostic_major(void *idx, uint16 *major, SiftErrBuf *eb);
SiftStatus
sift_cm_diagnostic_major(void *idx, uint16 *major, SiftErrBuf *eb)
{
	CF_TRY(eb,
		   SiftErrCtx	ctx;

		   sift_errctx_push_diagnostic(&ctx, RelationGetRelid((Relation) idx));
		   *major = sift_col_format_major(idx);
		   sift_errctx_pop(&ctx););
}
SiftStatus sift_cm_major(void *p0, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = sift_meta_resolve_major(p0))); }
SiftStatus sift_cm_not_null(uint64 u0, int64 key, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = sift_att_notnull_validated((Oid) u0, (AttrNumber) key))); }
SiftStatus sift_cm_open_inspect(uint64 oid, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = sift_col_open_inspect((Oid) oid, NULL))); }
SiftStatus sift_cm_option_notice(void *new_name, void *old_name, SiftErrBuf *eb) { CF_TRY(eb, (void) (new_name ? sift_relopt_alias_notice(old_name, new_name) : sift_relopt_removed_notice(old_name), 0)); }
SiftStatus sift_cm_or_constant(void *p0, void **out_p2, bool *out_b0, uint64 *out_u0, uint64 *out_u1, SiftErrBuf *eb) {
	CF_TRY(eb, const Node *q = p0;
	const List *args = IsA(q, OpExpr) ? ((const OpExpr *) q)->args : IsA(q, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) q)->useOr ? ((const ScalarArrayOpExpr *) q)->args : NIL;
	bool flip = IsA(q, OpExpr) && list_length(args) == 2 && IsA(linitial(args), Const);
	const Var *v = list_length(args) == 2 ? list_nth(args, flip) : NULL;
	const Const *cn = v ? list_nth(args, !flip) : NULL;
	if ((*out_p2 = v && IsA(v, Var) && IsA(cn, Const) && !cn->constisnull ? (void *) v : NULL))
	(*out_b0 = IsA(q, OpExpr)), (*out_u0 = *out_b0 ? (flip ? get_commutator(((const OpExpr *) q)->opno) : ((const OpExpr *) q)->opno) : ((const ScalarArrayOpExpr *) q)->opno), (*out_u1 = cn->constvalue));
}
SiftStatus
sift_cm_payload(uint64 u0, void **out_p0, int64 *out_i1, SiftErrBuf *eb)
{
	CF_TRY(eb, struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) u0));
		   ((*out_p0 = VARDATA_ANY(t)), (*out_i1 = VARSIZE_ANY_EXHDR(t))));
}
