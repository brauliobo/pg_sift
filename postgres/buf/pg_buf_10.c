#include "postgres.h"
#include "table/f2/ffi.h"
#include "access/genam.h"
#include "access/relation.h"
#include "access/skey.h"
#include "access/table.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "optimizer/optimizer.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"
#include "utils/tuplesort.h"
#include "utils/varlena.h"
#include "col/col.h"
#include "col/f2/agg/scan_int.h"
#include "col/granule/filter.h"
#include "col/f2/f2.h"
#include "col/f2/ffi.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/tier/ffi.h"
#include "col/skip/skip.h"
#include "col/f2/cube/int.h"
#include "col/pg.h"
#include "col/ffi.h"
#include "core/runtime.h"
#include "core/f2/meta.h"
#include "core/ffi.h"
#include "core/maint/ffi.h"
#include "core/cachebudget.h"
#include "core/sift.h"
#include "core/scan_types.h"
#include "col/f2/journal.h"
#include "utils/wait_event.h"
#include "postgres/ffi.h"
#include "access/attmap.h"
#include "access/htup_details.h"
#include "access/parallel.h"
#include "access/reloptions.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/indexing.h"
#include "catalog/namespace.h"
#include "catalog/objectaccess.h"
#include "catalog/partition.h"
#include "catalog/pg_class.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_inherits.h"
#include "commands/defrem.h"
#include "commands/vacuum.h"
#include "common/hashfn.h"
#include "executor/instrument.h"
#include "executor/spi.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "postmaster/autovacuum.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/syscache.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/meta.h"
#include "core/compat.h"
#include "core/pg.h"
#include "core/f2/ffi.h"
#include "core/limits.h"

/*
 * host_pg/f2_scope_pg_reads.c - PG C-API functions (Part B): catalog,
 * locks, snapshots, granule/part-read/col-delta/keystore/rowbuf, predicate
 * executor, tuplesort, ixscan, conn_probe, and fast-flip xlog leaves for
 * `sift-ffi::f2b_scope_ffi`.
 */


extern const struct {
	void (*sift_conn_probe_codec)(SiftConnProbe *p, SiftKeyMap *km);
	void (*sift_conn_pred_begin)(SiftConnPred *pr, Oid btree);
	bool (*sift_conn_pred_test)(const SiftConnPred *pr, TupleTableSlot *slot);
	void (*sift_conn_pred_end)(SiftConnPred *pr);
	void (*sift_conn_probe_keys)(SiftConnProbe *p, SiftConnProbeScan *s, const int64 *keys, uint32 n, SiftConnProbeFn each, void *arg);
} sift_fn_tbl_21_pg_fill;
#define sift_conn_probe_codec (sift_fn_tbl_21_pg_fill.sift_conn_probe_codec)
#define sift_conn_pred_begin (sift_fn_tbl_21_pg_fill.sift_conn_pred_begin)
#define sift_conn_pred_test (sift_fn_tbl_21_pg_fill.sift_conn_pred_test)
#define sift_conn_pred_end (sift_fn_tbl_21_pg_fill.sift_conn_pred_end)
#define sift_conn_probe_keys (sift_fn_tbl_21_pg_fill.sift_conn_probe_keys)

static inline bool sift_col_def_datum_ok(const SiftColDef *d, int nleaves) {
	if (d->lane != 0 || d->kind != SIFT_COLK_SCALAR || (d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_NOIMAGE)) || d->path[0] != '\0' || nleaves < sift_col_def_value_lanes(d))
		return false;
	switch (d->type) {
		case SIFT_COLT_MONEY:
		case SIFT_COLT_TIME:
		case SIFT_COLT_ENUM:
		case SIFT_COLT_NUMERIC:
		case SIFT_COLT_INTERVAL:
			return true;
		case SIFT_COLT_TEXT:
		case SIFT_COLT_UUID:
		case SIFT_COLT_BYTEA:
		case SIFT_COLT_VARLENA:
		case SIFT_COLT_MACADDR:
		case SIFT_COLT_MACADDR8:
		case SIFT_COLT_TIMETZ:
		case SIFT_COLT_OTHER:
			return d->store == SIFT_COLS_STR;
		default:
			return false;
	}
}
static inline bool sift_chunk_row_valid(const SiftChunk *c, int row) {
	if (c->ref->flags & SIFT_CHUNK_ALL_NULL)
		return false;
	return c->validity == NULL || ((c->validity[row >> 3] >> (row & 7)) & 1);
}
static inline const char * sift_col_delta_chain_page(const SiftColDeltaChain *c, int i) { return c->arena + (Size) i * BLCKSZ; }

StaticAssertDecl(sizeof(ScanKeyData) == 72, "ScanKeyData size must match pg_host");
StaticAssertDecl(sizeof(SiftIxScan) == 80, "SiftIxScan size must match pg_host");
StaticAssertDecl(sizeof(SiftXlog) == 80, "SiftXlog size must match pg_host");
StaticAssertDecl(sizeof(SiftChunk) == 88, "SiftChunk size must match pg_host");
StaticAssertDecl(sizeof(SiftColDeltaPatchIter) == 72, "SiftColDeltaPatchIter size must match pg_host");
StaticAssertDecl(sizeof(SiftU64Set) == 1080, "SiftU64Set size must match pg_host");

extern bool sift_f2_index_datum(const SiftColDef *d, Oid typid, int16 attlen, bool byval,
								const ColView *cv, int row, MemoryContext cx, Datum *value);
extern bool sift_f2_view_datum(const SiftColDef *d, const ColView *cv, int row, Datum *val, Form_pg_attribute att);
extern bool sift_rs_f2b_journal_row_cb(void *arg, TupleTableSlot *slot);
extern void sift_rs_f2b_lin_visit_cb(void *arg);
extern void sift_rs_f2b_preagg_floor_cb(void *arg);

static bool pg_settled_rec_cb(void *ctx, TransactionId xmin, CommandId cid pg_attribute_unused()) { return sift_xid_horizon_status(ctx, xmin) == SIFT_H_COMMITTED_OLD; }

static void
pg_map_peak_cb(void *arg)
{
	sift_phase_visit(sift_resource_id(scope_read_overlay, map_peak_visits, count));
	(void) sift_mem_used(arg);
}

static void
pg_pred_free(void *a)
{
	EState	   *es = (EState *) a;

	ExecResetTupleTable(es->es_tupleTable, false);
	FreeExecutorState(es);
}
static bool w5b_journal_row(void *arg, TupleTableSlot *slot) { return sift_rs_f2b_journal_row_cb(arg, slot); }

static bool
f2s_lock_oid_nowait(Oid oid)
{
	return ConditionalLockRelationOid(oid, AccessShareLock);
}

static Relation
f2s_table_open_fact_nowait(Relation rel)
{
	Oid			heap_oid = sift_scope_fact_oid(rel);

	if (CheckRelationOidLockedByMe(heap_oid, AccessShareLock, true) ||
		ConditionalLockRelationOid(heap_oid, AccessShareLock))
		return table_open(heap_oid, NoLock);
	return NULL;
}

static bool
f2s_lock_heap_nowait(Relation index, Oid *heap_oid_out, Relation *heap_out, bool *locked_out)
{
	const Oid	heap_oid = index->rd_index->indrelid;
	bool		locked = false;
	Relation	heap = NULL;

	*heap_oid_out = heap_oid;
	*heap_out = NULL;
	*locked_out = false;
	if (!CheckRelationOidLockedByMe(heap_oid, AccessShareLock, true)) {
		if (!ConditionalLockRelationOid(heap_oid, AccessShareLock))
			return false;
		locked = true;
	}
	heap = try_relation_open(heap_oid, NoLock);
	if (heap == NULL && locked) {
		UnlockRelationOid(heap_oid, AccessShareLock);
		locked = false;
	}
	*heap_out = heap;
	*locked_out = locked;
	return true;
}
static List * f2s_add_nonnull(List *pred, Relation rel, AttrNumber att) {
	Form_pg_attribute f;
	NullTest   *nt;

	if (att <= 0)
		return pred;
	f = TupleDescAttr(rel->rd_att, att - 1);
	nt = makeNode(NullTest);
	nt->arg = (Expr *) makeVar(1, att, f->atttypid, f->atttypmod, f->attcollation, 0);
	nt->nulltesttype = IS_NOT_NULL;
	nt->location = -1;
	return lappend(pred, nt);
}
static List * f2s_pred_with_nonnull(Relation rel, Relation ix, AttrNumber key, AttrNumber cover) {
	List	   *pred = f2s_add_nonnull(RelationGetIndexPredicate(ix), rel, key);

	return f2s_add_nonnull(pred, rel, cover);
}
#define PG_LEAF(signature, ...) \
    extern signature; signature { SiftStatus status; SIFT_HOST_TRY(error, status) { __VA_ARGS__ } SIFT_HOST_CATCH(); return status; }
PG_LEAF(SiftStatus sift_f2s_pg_table_open_w4_table_open_fact(void *p0, void **out_p1, SiftErrBuf *error), (*out_p1) = ((Relation) p0)->rd_index == NULL ? p0 : table_open(sift_scope_fact_oid((Relation) p0), AccessShareLock);)
PG_LEAF(SiftStatus sift_f2s_pg_f2s_table_open_fact_nowait(void *p0, void **out_p1, SiftErrBuf *error), (*out_p1) = f2s_table_open_fact_nowait((Relation) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_f2s_lock_heap_nowait(void *p0, void **out_p1, uint64 *out_u1, uint64 *out_u2,
													SiftErrBuf *error),
		Oid hoid = InvalidOid;
		Relation heap = NULL;
		bool locked = false;
		(void) f2s_lock_heap_nowait((Relation) p0, &hoid, &heap, &locked);
		(*out_u1) = hoid;
		(*out_p1) = heap;
		(*out_u2) = locked;)
PG_LEAF(SiftStatus sift_f2s_pg_table_open_collect_derived_vec(uint64 u1, void **out_p0, SiftErrBuf *error), (*out_p0) = table_open(sift_rel_must_exist((Oid) u1), AccessShareLock);)
PG_LEAF(SiftStatus sift_f2s_pg_try_relation_open(uint64 u1, void **out_p0, SiftErrBuf *error), (*out_p0) = try_relation_open((Oid) u1, NoLock);)
PG_LEAF(SiftStatus sift_f2s_pg_index_open(uint64 u1, void **out_p0, SiftErrBuf *error), (*out_p0) = index_open((Oid) u1, AccessShareLock);)
PG_LEAF(SiftStatus sift_f2s_pg_try_index_open_nowait(uint64 u1, void **out_p0, SiftErrBuf *error), (*out_p0) = sift_try_index_open_nowait((Oid) u1, AccessShareLock, NULL);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_fact_oid(void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = sift_scope_fact_oid((Relation) p0);)
#ifdef SIFT_TESTING
PG_LEAF(SiftStatus sift_f2s_pg_relation_open(uint64 u1, void **out_p0, SiftErrBuf *error), (*out_p0) = relation_open((Oid) u1, AccessShareLock);)
#endif
PG_LEAF(SiftStatus sift_f2s_pg_f2s_lock_oid_nowait(uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = (uint64) f2s_lock_oid_nowait((Oid) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_conn_relation_oid(void *p0, void *p1, uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = (uint64) sift_conn_relation_oid((Oid) u1, (const char *) p0, (const char *) p1, NoLock, true);)
PG_LEAF(SiftStatus sift_f2s_pg_relid_relam(uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = (uint64) sift_relid_relam((Oid) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_derived_base_oid(void *p0, uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = (uint64) sift_derived_base_oid((Relation) p0, (Oid) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_am_oid_is_derived(uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = (uint64) sift_am_oid_is_derived(get_rel_relam((Oid) u1));)
PG_LEAF(SiftStatus sift_f2s_pg_list_lookup_option(void *p0, void **out_p1, SiftErrBuf *error),
		const char *opt = sift_list_lookup_option((Relation) p0);
		(*out_p1) = opt != NULL ? (void *) sift_list_lookup_parse(opt, "") : NULL;)
PG_LEAF(SiftStatus sift_f2s_pg_relation_get_index_list(void *p0, void **out_p1, SiftErrBuf *error), (*out_p1) = RelationGetIndexList((Relation) p0);)
PG_LEAF(
	SiftStatus sift_f2s_pg_catalog_ams(uint64 *out_u1, uint64 *out_u2, uint64 *out_u3, uint64 *out_u4,
									   SiftErrBuf *error),
	const SiftCatalog *cat = sift_catalog();
	{
		(*out_u1) = cat->scope_am;
		(*out_u2) = cat->preagg_am;
		(*out_u3) = cat->col_am;
		(*out_u4) = cat->tbl_am;
	})
PG_LEAF(SiftStatus sift_f2s_pg_relation_get_index_predicate(void *p0, void **out_p1, SiftErrBuf *error), (*out_p1) = (void *) RelationGetIndexPredicate((Relation) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_relation_get_index_expressions(void *p0, void **out_p1, SiftErrBuf *error), (*out_p1) = (void *) RelationGetIndexExpressions((Relation) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_pull_var_clause(void *p0, void **out_p1, SiftErrBuf *error), (*out_p1) = (void *) pull_var_clause((Node *) p0, 0);)
PG_LEAF(SiftStatus sift_f2s_pg_predicate_implied_by(void *p0, void *p1, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = predicate_implied_by((List *) p0, (List *) p1, false);)
PG_LEAF(SiftStatus sift_f2s_pg_derived_predicate_ok(void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = sift_derived_predicate_ok((List *) p0, false);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_resolve(void *p0, void *p1, uint64 u1, SiftErrBuf *error), sift_scope_resolve((Relation) p0, (Relation) p1, false, u1 != 0 ? SIFT_JOURNAL_EMPTY : SIFT_JOURNAL_PLAIN);
	sift_scope_start((Relation) p0, (Relation) p1, true);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_journals_validate(SiftErrBuf *error), sift_scope_journals_validate();)
PG_LEAF(SiftStatus sift_f2s_pg_scope_keystores(void *p0, void *p1, SiftErrBuf *error), sift_scope_keystores((Relation) p0, (Relation) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_take(int64 i0, void *p0, void *p1, void *p2, int64 *out_i1, SiftErrBuf *error), (*out_i1) = (int32) sift_scope_take((Relation) p0, (int) i0, (Snapshot) p1, (SiftConnStamp *) p2);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_vouch(int64 i0, void *p0, void *p1, void *p2, int64 *out_i1, SiftErrBuf *error), (*out_i1) = (int32) sift_scope_vouch((Relation) p0, (int) i0, (const SiftConnStamp *) p1, (Snapshot) p2);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_changed(int64 i0, void *p0, void *p1, void *p2, void *p3, void *p4, void *p5,
											 uint64 u1, uint64 u2, int64 *out_i1, SiftErrBuf *error),
		(*out_i1) = (int32) sift_scope_changed((Relation) p0, (int) i0, (const SiftConnStamp *) p1, (Snapshot) p2,
											   (uint32) u1, (const int64 *) p3, (uint32) u2, (SiftKeyMap *) p4,
											   (SiftConnKeys *) p5);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_has_journal(int64 i0, void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = sift_scope_has_journal((Relation) p0, (int) i0);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_relation(void *p0, void *p1, void *p2, int64 *out_i1, int64 *out_i2,
											  void **out_p3, SiftErrBuf *error),
		Relation rel = NULL;
		AttrNumber ca = 0;
		AttrNumber cb = 0;
		sift_scope_relation((Relation) p0, (Relation) p1, (const SiftScopeSpec *) p2, &rel, &ca, &cb);
		(*out_p3) = rel;
		(*out_i1) = ca;
		(*out_i2) = cb;)
PG_LEAF(SiftStatus sift_f2s_pg_scope_relation_index(void *p0, void *p1, void *p2, int64 *out_i1, int64 *out_i2,
													void **out_p3, uint64 *out_u1, SiftErrBuf *error),
		Relation rel = NULL;
		AttrNumber ca = 0;
		AttrNumber cb = 0;
		(*out_u1) = sift_scope_relation_index((Relation) p0, (Relation) p1, (const SiftScopeSpec *) p2, &rel, &ca,
											  &cb);
		(*out_p3) = rel;
		(*out_i1) = ca;
		(*out_i2) = cb;)
PG_LEAF(SiftStatus sift_f2s_pg_scope_hop_index(int64 i0, void *p0, void *p1, void *p2, int64 *out_i1, int64 *out_i2,
											   void **out_p3, uint64 *out_u1, SiftErrBuf *error),
		Relation rel = NULL;
		AttrNumber ca = 0;
		AttrNumber cb = 0;
		(*out_u1) = sift_scope_hop_index((Relation) p0, (Relation) p1, (const SiftScopeSpec *) p2, (int) i0, &rel,
										 &ca, &cb);
		(*out_p3) = rel;
		(*out_i1) = ca;
		(*out_i2) = cb;)
PG_LEAF(SiftStatus sift_f2s_pg_lappend_int(int64 i0, void *p0, SiftErrBuf *error), *(List **) p0 = lappend_int(*(List **) p0, (int) i0);)
PG_LEAF(SiftStatus sift_f2s_pg_lappend(void *p0, void *p1, SiftErrBuf *error), *(List **) p0 = lappend(*(List **) p0, p1);)
PG_LEAF(SiftStatus sift_f2s_pg_lappend_oid(void *p0, uint64 u1, SiftErrBuf *error), *(List **) p0 = lappend_oid(*(List **) p0, (Oid) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_split_identifier_string(void *p0, void **out_p1, uint64 *out_u1, SiftErrBuf *error),
		List *out = NIL;
		(*out_u1) = SplitIdentifierString(pstrdup((const char *) p0), ',', &out);
		(*out_p1) = out;)
PG_LEAF(SiftStatus sift_f2s_pg_is_in_parallel_mode_register_latest_snap(void **out_p0, SiftErrBuf *error),
		(*out_p0) = (IsInParallelMode() ? (ActiveSnapshotSet() ? RegisterSnapshot(GetActiveSnapshot()) : NULL)
										: RegisterSnapshot(GetLatestSnapshot()));)
PG_LEAF(SiftStatus sift_f2s_pg_get_latest_snapshot(void **out_p0, SiftErrBuf *error), (*out_p0) = GetLatestSnapshot();)
PG_LEAF(SiftStatus sift_f2s_pg_register_snapshot_w6b_latest_snapshot(void **out_p0, SiftErrBuf *error), (*out_p0) = RegisterSnapshot(GetLatestSnapshot());)
PG_LEAF(SiftStatus sift_f2s_pg_register_snapshot_w6b_tx_snapshot(void **out_p0, SiftErrBuf *error), (*out_p0) = RegisterSnapshot(GetTransactionSnapshot());)
PG_LEAF(SiftStatus sift_f2s_pg_vacuum_maint_snap(uint64 u1, void **out_p0, SiftErrBuf *error),
		Snapshot sn = sift_vacuum_maint_snap(true);
		(*out_p0) = u1 != 0 && sn != NULL ? RegisterSnapshot(sn) : sn;)
PG_LEAF(
	SiftStatus sift_f2s_pg_stage_has_pending(void *p0, void *p1, int64 *out_i0, SiftErrBuf *error),
	Relation base = (Relation) p0;
	Snapshot snap = (Snapshot) p1;
	if (base->rd_index == NULL)
		(*out_i0) = sift_stage_has_pending(base) ? SIFT_SCOPE_STAGED : SIFT_SCOPE_READY;
	else if (sift_col_rel(base)->stale)(*out_i0) = SIFT_SCOPE_STALE; else {
		Relation h = table_open(sift_rel_must_exist(base->rd_index->indrelid), AccessShareLock);
		SiftScopeReadiness st = sift_f2_track_readiness(base, h, snap);
		table_close(h, AccessShareLock);
		if (st != SIFT_SCOPE_READY)
			(*out_i0) = st;
		else if (sift_stage_rows(base) > 0)
			(*out_i0) = SIFT_SCOPE_STAGED;
		else {
			int ns = 0;
			(void) sift_stage_dead(base, snap, &ns);
			(*out_i0) = ns != 0 ? SIFT_SCOPE_STAGED : SIFT_SCOPE_READY;
		}
	})
PG_LEAF(SiftStatus sift_f2s_pg_derived_request_delayed(void *p0, SiftErrBuf *error), sift_derived_request_delayed((Relation) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_tbl_f2_fold_col_deltas(void *p0, uint64 u1, SiftErrBuf *error), u1 != 0 ? sift_tbl_f2_fold_col_deltas((Relation) p0, "build a scope index on") : sift_tbl_f2_flush_all_slabs((Relation) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_part_granule_dir(void *p0, void *p1, void **out_p2, SiftErrBuf *error), (*out_p2) = (void *) sift_part_granule_dir((Relation) p0, (SiftPart *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_part_read_granule_cols(void *p0, void *p1, void *p2, void *p3, uint64 u1,
													  void **out_p4, SiftErrBuf *error),
		(*out_p4) = sift_part_read_granule_cols((Relation) p0, (SiftPart *) p1, (uint32) u1, (const bool *) p2,
												(SiftGranuleDesc *) p3);)
PG_LEAF(SiftStatus sift_f2s_pg_part_read_granule_into(void *p0, void *p1, void *p2, void *p3, void *p4, uint64 u1,
													  SiftErrBuf *error),
		sift_part_read_granule_into((Relation) p0, (SiftPart *) p1, (uint32) u1, (const bool *) p2,
									(const SiftGranuleDesc *) p3, (char *) p4);)
PG_LEAF(SiftStatus sift_f2s_pg_part_read_ranges(int64 i0, void *p0, void *p1, void *p2, void *p3,
												SiftErrBuf *error),
		sift_part_read_ranges((Relation) p0, (SiftPart *) p1, (const SiftByteRange *) p2, (int) i0, (char *) p3,
							  SIFT_IOS_MAINT_SEQ);)
PG_LEAF(SiftStatus sift_f2s_pg_part_read_nonnull_rows(int64 i0, void *p0, void *p1, void *p2, void *p3, uint64 u1,
													  uint64 *out_u2, SiftErrBuf *error),
		(*out_u2) = sift_part_read_nonnull_rows((Relation) p0, (SiftPart *) p1, (const SiftGranuleDesc *) p2,
												(int) i0, (uint16 *) p3, (uint32) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_part_read_vers(void *p0, void *p1, void *p2, uint64 u1, void **out_p3, SiftErrBuf *error), (*out_p3) = sift_part_read_vers((Relation) p0, (SiftPart *) p1, (const SiftGranuleDesc *) p2, (uint32) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_part_read_tstride(void *p0, void *p1, uint64 u1, int64 *out_i0, void **out_p2,
												 SiftErrBuf *error),
		int n = 0;
		(*out_p2) = sift_part_read_tstride((Relation) p0, (SiftPart *) p1, (uint32) u1, &n);
		(*out_i0) = n;)
PG_LEAF(SiftStatus sift_f2s_pg_part_read_tids(void *p0, void *p1, void *p2, uint64 u1, void **out_p3, SiftErrBuf *error), (*out_p3) = sift_part_read_tids((Relation) p0, (SiftPart *) p1, (const SiftGranuleDesc *) p2, (uint32) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_part_dict_load(int64 i0, void *p0, void *p1, void **out_p2, SiftErrBuf *error), (*out_p2) = (void *) sift_part_dict_load((Relation) p0, (SiftPart *) p1, (int) i0, SIFT_DICT_KIND_STR);)
PG_LEAF(SiftStatus sift_f2s_pg_tier_host_prime(int64 i0, void *p0, void *p1, SiftErrBuf *error), sift_tier_host_prime((Relation) p0, (const SiftPartDesc *const *) p1, (int) i0);)
PG_LEAF(SiftStatus sift_f2s_pg_granule_open_part(void *p0, void *p1, void *p2, void *p3, void *p4, uint64 u1,
												 SiftErrBuf *error),
		*(SiftGranuleView *) p4 = sift_granule_open_part((Relation) p0, (SiftPart *) p1, (const char *) p2,
														 (uint32) u1, (const SiftGranuleDesc *) p3);)
PG_LEAF(SiftStatus sift_f2s_pg_granule_tids(void *p0, void *p1, SiftErrBuf *error), sift_granule_tids((const SiftGranuleView *) p0, (uint64 *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_granule_ints(int64 i0, void *p0, void *p1, void *p2, SiftErrBuf *error), sift_granule_ints((const SiftGranuleView *) p0, (int) i0, (int64 *) p1, (bool *) p2);)
PG_LEAF(SiftStatus sift_f2s_pg_granule_f8(int64 i0, void *p0, void *p1, void *p2, SiftErrBuf *error), sift_granule_f8((const SiftGranuleView *) p0, (int) i0, (double *) p1, (bool *) p2);)
PG_LEAF(SiftStatus sift_f2s_pg_granule_strs(int64 i0, void *p0, void *p1, SiftErrBuf *error), sift_granule_strs((const SiftGranuleView *) p0, (int) i0, (SiftStrCell *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_granule_str_codes(int64 i0, void *p0, void *p1, void *p2, void *p3, uint64 *out_u1,
												 SiftErrBuf *error),
		(*out_u1) = sift_granule_str_codes((const SiftGranuleView *) p0, (int) i0, (uint32 *) p1, (bool *) p2,
										   (SiftGranuleDict *) p3);)
PG_LEAF(SiftStatus sift_f2s_pg_granule_point_strs(int64 i0, void *p0, void *p1, void *p2, uint64 u1, SiftErrBuf *error), sift_granule_point_strs((const SiftGranuleView *) p0, (int) i0, (const uint16 *) p1, (uint16) u1, (SiftStrCell *) p2);)
PG_LEAF(SiftStatus sift_f2s_pg_granule_point_ints(int64 i0, void *p0, void *p1, void *p2, void *p3, uint64 u1,
												  SiftErrBuf *error),
		sift_granule_point_ints((const SiftGranuleView *) p0, (int) i0, (const uint16 *) p1, (uint16) u1,
								(int64 *) p2, (bool *) p3);)
PG_LEAF(SiftStatus sift_f2s_pg_granule_point_f8(int64 i0, void *p0, void *p1, void *p2, void *p3, uint64 u1,
												SiftErrBuf *error),
		sift_granule_point_f8((const SiftGranuleView *) p0, (int) i0, (const uint16 *) p1, (uint16) u1,
							  (double *) p2, (bool *) p3);)
PG_LEAF(SiftStatus sift_f2s_pg_granule_tags(int64 i0, void *p0, void *p1, SiftErrBuf *error), sift_granule_tags((const SiftGranuleView *) p0, (int) i0, (uint8 *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_build_col_map(void *p0, void *p1, void *p2, void **out_p3, SiftErrBuf *error), (*out_p3) = ((const SiftF2Store *) p0)->host->build_col_map != NULL
	? ((const SiftF2Store *) p0)->host->build_col_map((const SiftF2Store *) p0, (Relation) p1, (SiftPart *) p2, CurrentMemoryContext) : NULL;)
PG_LEAF(SiftStatus sift_f2s_pg_derived_part_id(void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = sift_derived_part_id((Relation) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_pag_group(int64 i0, void *p0, void *p1, uint64 u1, int64 *out_i1, void **out_p2,
										 uint64 *out_u2, uint64 *out_u3, SiftErrBuf *error),
		const SiftPreaggPart *pp = (const SiftPreaggPart *) p0;
		const SiftPreaggGroupHdr *grp = sift_pag_group(&pp->cube[(int) i0], (const char *) p1, (uint32) u1);
		(*out_p2) = (void *) grp;
		(*out_u2) = grp->row_count;
		(*out_u3) = grp->dim_null_mask;
		(*out_i1) = grp->keys[0];)
PG_LEAF(SiftStatus sift_f2s_pg_pag_measure(int64 i0, int64 i1, void *p0, void *p1, uint64 *out_u1,
										   SiftErrBuf *error),
		(*out_u1) = sift_pag_measure(&((const SiftPreaggPart *) p0)->cube[(int) i0],
									 (const SiftPreaggGroupHdr *) p1, (int) i1)
						->flags;)
PG_LEAF(SiftStatus sift_f2s_pg_dict_pred_prepare(void *p0, void *p1, void **out_p2, uint64 *out_u1,
												 SiftErrBuf *error),
		const SiftPartDict *dt = (const SiftPartDict *) p1;
		const SiftDictPredCache *dc = dt != NULL ? sift_dict_pred_prepare((const SiftColPred *) p0, dt->n, dt->off,
																		  dt->bytes)
												 : NULL;
		(*out_p2) = (void *) dc;
		(*out_u1) = dc != NULL ? (uint64) dc->n_matches : UINT64_MAX;)
PG_LEAF(SiftStatus sift_f2s_pg_col_delta_data_head(void *p0, void *p1, uint64 u1, uint64 u2, uint64 *out_u3, SiftErrBuf *error), SiftColDeltaDiskReader disk = {.rel = (Relation) p0, .part_id = (uint32) u1, .snap_manifest_ver = u2};
	(*out_u3) = sift_col_delta_data_head(&disk, (const SiftPartTailView *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_col_delta_disk_reader(void *p0, uint64 u1, uint64 u2, uint64 u3, uint64 *out_u4,
													 uint64 *out_u5, uint64 *out_u6, uint64 *out_u7,
													 SiftErrBuf *error),
		SiftColDeltaDiskReader disk = {.rel = (Relation) p0, .part_id = (uint32) u1, .snap_manifest_ver = u2};
		SiftColDeltaPageReader rdr = sift_col_delta_disk_reader(&disk);
		PGAlignedBlock page;
		BlockNumber blk = (BlockNumber) u3;
		const char *why = rdr.read(rdr.ctx, blk, page.data);
		const SiftColDeltaPageData *h = sift_col_delta_page_hdr(page.data);
		if (why == NULL)
			why = sift_col_delta_page_check(page.data);
		if (why != NULL)
			SIFT_CORRUPT((Relation) p0, "%s (block %u).", why, blk);
		(*out_u4) = U64FromFullTransactionId(h->min_xid);
		(*out_u5) = U64FromFullTransactionId(h->max_xid);
		(*out_u6) = h->attnum_bloom;
		(*out_u7) = h->prev_blk;)
PG_LEAF(SiftStatus sift_f2s_pg_palloc(void *p0, void *p1, uint64 u1, uint64 u2, uint64 u3, void **out_p2,
									  SiftErrBuf *error),
		SiftXidHorizonCache *now = palloc(sizeof(*now));
		SiftColDeltaOps ops;
		const char *why = NULL;
		sift_xid_horizon_init(now, FullTransactionIdFromU64(u3));
		sift_col_delta_ops_make(&ops, now, pg_settled_rec_cb);
		(*out_p2) = sift_col_delta_build_part_map((SiftColDeltaChain *) p1, u1, (uint32) u2, &ops, &why, NULL);
		pfree(now);
		if (why != NULL) SIFT_SEG_CORRUPT((Relation) p0, u1, "%s", why);)
PG_LEAF(
	SiftStatus sift_f2s_pg_col_delta_patch_next(void *p0, int64 *out_i0, void **out_p1, uint64 *out_u1,
												uint64 *out_u2, uint64 *out_u3, SiftErrBuf *error),
	const SiftColDeltaPatch *pt = sift_col_delta_patch_next((SiftColDeltaPatchIter *) p0);
	(*out_p1) = (void *) pt; if (pt != NULL) {
		(*out_i0) = pt->attnum;
		(*out_u1) = pt->row_ordinal;
		(*out_u2) = pt->flags;
		(*out_u3) = sift_col_delta_patch_bits(pt);
	})
PG_LEAF(SiftStatus sift_f2s_pg_cdi_snapshot_map(void *p0, void *p1, void *p2, void *p3, void *p4, uint64 u1,
												void **out_p6, SiftErrBuf *error),
		(*out_p6) = sift_cdi_snapshot_map((SiftDeltaPart){(Relation) p0, (const SiftPartitionEntry *) p1,
														  (const SiftPartTailView *) p2, u1, (SiftPart *) p3,
														  (SiftXidCache *) p4, NULL});)
PG_LEAF(SiftStatus sift_f2s_pg_open(int64 i0, void *p0, void *p1, void *p2, void *p3, void **out_p4,
									SiftErrBuf *error),
		SiftF2ScopeParts *p = (SiftF2ScopeParts *) p0;
		SiftDeltaReader *rdr = (SiftDeltaReader *) p3;
		int k = (int) i0;
		SiftColDeltaMapObserver obs = {.before_release = pg_map_peak_cb,
									   .arg = p2,
									   .pages_read = sift_scope_xs_on ? &sift_scope_xs.delta.pages : NULL};
		*rdr = (SiftDeltaReader){.snapshot = p->snap};
		sift_f2_delta_ops.open(rdr, &(SiftDeltaPart){p->rel, &p->mr.entries[k], &p->tails[k], p->mr.version,
													 (SiftPart *) p1, &p->xc, &obs});
		(*out_p4) = (void *) rdr->source;)
PG_LEAF(SiftStatus sift_f2s_pg_next(void *p0, void **out_p1, SiftErrBuf *error), (*out_p1) = (void *) sift_f2_delta_ops.next((SiftDeltaReader *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_col_delta_page_hdr(int64 i0, void *p0, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = sift_col_delta_page_hdr(sift_col_delta_chain_page((const SiftColDeltaChain *) p0, (int) i0))->attnum_bloom;)
PG_LEAF(SiftStatus sift_f2s_pg_rowbuf_cell(int64 i0, int64 i1, void *p0, void *p1, SiftErrBuf *error),
		const SiftCell c = sift_rowbuf_cell((const SiftRowBuf *) p0, (int) i0, (int) i1);
		char *cp = c.s != NULL && !c.isnull ? memcpy(palloc(c.slen + 1), c.s, c.slen) : NULL;
		if (cp != NULL)
			cp[c.slen] = '\0';
		*(SiftF2ScopeCell *) p1 = (SiftF2ScopeCell){
			.i = c.i, .f = c.f, .s = cp, .len = c.slen, .isnull = c.isnull, .tag = c.tag};)
PG_LEAF(SiftStatus sift_f2s_pg_keystore_open(uint64 u1, void **out_p0, SiftErrBuf *error),
		SiftKeyStore *ks = sift_keystore_open((Oid) u1, AccessShareLock);
		sift_keystore_refresh(ks);
		(*out_p0) = ks;)
PG_LEAF(SiftStatus sift_f2s_pg_keystore_close(void *p0, SiftErrBuf *error), sift_keystore_close((SiftKeyStore *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_keymap_bytes(int64 i0, void *p0, void *p1, void **out_p2, uint64 *out_u1, SiftErrBuf *error), uint32		len = 0;
	(*out_p2) = (void *) (i0 < 0 ? sift_keymap_bytes((SiftKeyMap *) p0, i0, &len) : sift_keystore_string((SiftKeyStore *) p1, (uint32) i0, &len));
	(*out_u1) = len;)
PG_LEAF(SiftStatus sift_f2s_pg_keystore_find_code(void *p0, void *p1, void *p2, uint64 u1, int64 *out_i0,
												  uint64 *out_u2, SiftErrBuf *error),
		int64 code = 0;
		(*out_u2) = (code = sift_keystore_find_code((SiftKeyStore *) p1, (const char *) p2, (uint32) u1)) >= 0 ||
					sift_keymap_find_bytes((SiftKeyMap *) p0, (const char *) p2, (uint32) u1, &code);
		(*out_i0) = code;)
PG_LEAF(SiftStatus sift_f2s_pg_keystore_word_codes(void *p0, void *p1, void *p2, void *p3, void *p4, void *p5,
												   uint64 u1, uint64 u2, uint64 *out_u3, SiftErrBuf *error),
		(*out_u3) = sift_keystore_word_codes((SiftKeyStore *) p0, (const int64 *) p1, (uint32) u1, (int64 **) p2,
											 (uint32 *) p3, (uint32 *) p4, (bool *) p5, (uint32) u2);)
PG_LEAF(SiftStatus sift_f2s_pg_keystore_find(int64 i0, void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = sift_keystore_find((Relation) p0, (AttrNumber) i0);)
PG_LEAF(SiftStatus sift_f2s_pg_cdict_intern(void *p0, void *p1, uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = sift_cdict_intern((SiftCDict *) p0, (const char *) p1, (uint32) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_pair_iter_close(void *p0, SiftErrBuf *error), sift_pair_iter_close((SiftPairIter *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_uncommitted_guard_track_part(void *p0, void *p1, uint64 u1, uint64 u2,
															SiftErrBuf *error),
		sift_uncommitted_guard_track_part(u2 != 0 ? &((struct SiftDerivedBuild *) p0)->guard
												  : (SiftUncommittedGuard *) p0,
										  (const SiftPartDesc *) p1, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_derived_identity(void *p0, void *p1, void *p2, void *p3, SiftErrBuf *error), SiftDerivedBase base = {.rel = (Relation) p0, .store = (SiftF2Store *) p1};
	*(SiftDerivedLinkHeader *) p3 = sift_derived_identity(&base, (Relation) p2);)
PG_LEAF(SiftStatus sift_f2s_pg_col_meta_read_transform_find_lineage_ref(void *p0, void *p1, uint64 *out_u1,
																		SiftErrBuf *error),
		SiftColMetaPageData m = sift_col_meta_read((Relation) p0);
		(*out_u1) = sift_transform_find_lineage_ref((Relation) p0, &m, (SiftManifestScopeRef *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_run_in_subxact(void *p0, void *p1, uint64 u1, uint64 u2, uint64 *out_u3,
											  SiftErrBuf *error),
		ErrorData *e = sift_run_in_subxact(u1 != 0 ? sift_rs_f2b_preagg_floor_cb : sift_rs_f2b_lin_visit_cb, p0,
										   NULL, NULL, 0);
		if (e != NULL) sift_subxact_warn_free(e,
											  u1 != 0 ? "derived index %s failed to report synced version during "
														"lineage prune of \"%s\"; holding retention floor"
													  : "derived scope index %s failed to report references during "
														"cleanup of \"%s\"; retaining bridge and lineage",
											  sift_rel_label((Oid) u2), RelationGetRelationName((Relation) p1));
		(*out_u3) = e != NULL;)
PG_LEAF(SiftStatus sift_f2s_pg_u64set_init(void *p0, uint64 u1, SiftErrBuf *error), sift_u64set_init((SiftU64Set *) p0, (uint32) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_u64set_add(void *p0, uint64 u1, SiftErrBuf *error), (void) sift_u64set_add((SiftU64Set *) p0, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_u64set_free(void *p0, SiftErrBuf *error), sift_u64set_free((SiftU64Set *) p0);)
PG_LEAF(
	SiftStatus sift_f2s_pg_par_pool_start(int64 i0, void *p0, void *p1, void *p2, SiftErrBuf *error),
	void (*loop_fn)(int, void *);
	void (*stop_fn)(void *);
	memcpy(&loop_fn, &p0, sizeof(loop_fn));
	memcpy(&stop_fn, &p1, sizeof(stop_fn));
	PG_TRY(); {
		sift_par_pool_start((int) i0, loop_fn, stop_fn, p2);
		loop_fn(0, p2);
	} PG_FINALLY();
	{
		stop_fn(p2);
		sift_par_pool_drain();
	} PG_END_TRY();)
PG_LEAF(SiftStatus sift_f2s_pg_dsa_allocate(void *p0, void *p1, uint64 u1, uint64 *out_u2, SiftErrBuf *error),
		dsa_pointer dp = dsa_allocate((dsa_area *) p0, (Size) u1);
		memcpy(dsa_get_address((dsa_area *) p0, dp), p1, (Size) u1);
		(*out_u2) = dp;)
PG_LEAF(SiftStatus sift_f2s_pg_dsa_free(void *p0, uint64 u1, SiftErrBuf *error), dsa_free((dsa_area *) p0, (dsa_pointer) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_par_barrier_await(int64 i0, int64 i1, void *p0, void *p1, uint64 *out_u1,
												 SiftErrBuf *error),
		SiftParMember *mem = (SiftParMember *) p0;
		int sub = (int) i0;
		(*out_u1) = 1;
		if (sub == 1)
			sift_par_barrier_await(mem, (int) i1, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
		else if (sub == 2)
			sift_par_barrier_lead(mem, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
		else if (sub == 3)
			sift_par_barrier_finish(mem);
		else if (sub == 4)
			(ConditionVariableCancelSleep(), sift_par_barrier_leave(mem));
		else if (sub == 5)
			sift_par_barrier_join(mem, (SiftParBarrier *) p1, NULL);
		else if (sub == 6)(*out_u1) = sift_par_barrier_arrive(mem, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);)
PG_LEAF(SiftStatus sift_f2s_pg_par_enter(void **out_p0, SiftErrBuf *error), (*out_p0) = sift_par_enter(false);)
PG_LEAF(SiftStatus sift_f2s_pg_register_snapshot_w6b_par_setup(int64 i0, void *p0, void *p1, uint64 u1, uint64 u2,
															   uint64 *out_u3, SiftErrBuf *error),
		SiftParLeader *ldr = (SiftParLeader *) p0;
		ldr->snapshot = RegisterSnapshot((Snapshot) p1);
		(*out_u3) = sift_par_setup(ldr, "sift_f2_scope_par_worker", (int) i0, (Size) u1, (Size) u2, ldr->snapshot);
		if (*out_u3)
			elog(DEBUG1, "scope launch layout=%zu lengths=%zu dsm=%zu", (Size) u1, (Size) u2, dsm_segment_map_length(ldr->pcxt->seg));)
PG_LEAF(SiftStatus sift_f2s_pg_par_launch(int64 i0, void *p0, void *p1, void *p2, void *p3, int64 *out_i1,
										  uint64 *out_u1, SiftErrBuf *error),
		SiftParLeader *ldr = (SiftParLeader *) p0;
		bool ok = sift_par_launch(ldr, (const char *) p1, (Relation) p2, (int) i0, (SiftParMember *) p3);
		(*out_u1) = ok;
		(*out_i1) = ok ? ldr->pcxt->nworkers_launched : 0;)
PG_LEAF(SiftStatus sift_f2s_pg_scope_am_options(void *p0, void *p1, SiftErrBuf *error), sift_scope_am_options((Relation) p0, (SiftScopeOptions *) p1);)
PG_LEAF(
	SiftStatus sift_f2s_pg_null_test(void *p0, int64 *out_i0, uint64 *out_u1, uint64 *out_u2, SiftErrBuf *error),
	const List *pred = (const List *) p0;
	if (list_length(pred) == 1 && IsA(linitial(pred), NullTest)) {
		NullTest *t = linitial_node(NullTest, pred);
		if (!t->argisrow && IsA(t->arg, Var)) {
			(*out_u1) = 1;
			(*out_i0) = ((Var *) t->arg)->varattno;
			(*out_u2) = t->nulltesttype == IS_NULL;
		}
	})
PG_LEAF(SiftStatus sift_f2s_pg_create_executor_state(void *p0, void *p1, void **out_p2, void **out_p3,
													 void **out_p4, void **out_p5, SiftErrBuf *error),
		EState *es = CreateExecutorState();
		MemoryContextCallback *cb = palloc_object(MemoryContextCallback);
		MemoryContextSetParent(es->es_query_cxt, NULL);
		*cb = (MemoryContextCallback){.func = pg_pred_free, .arg = es};
		MemoryContextRegisterResetCallback(CurrentMemoryContext, cb);
		(*out_p2) = es;
		(*out_p3) = ExecPrepareQual((List *) p0, es);
		(*out_p4) = GetPerTupleExprContext(es);
		(*out_p5) = ExecInitExtraTupleSlot(es, CreateTupleDescCopy((TupleDesc) p1), &TTSOpsVirtual);
		((ExprContext *) (*out_p4))->ecxt_scantuple = (TupleTableSlot *) (*out_p5);)
PG_LEAF(SiftStatus sift_f2s_pg_exec_clear_tuple(void *p0, void *p1, void **out_p2, SiftErrBuf *error),
		ExecClearTuple((TupleTableSlot *) p0);
		ResetExprContext((ExprContext *) p1);
		(*out_p2) = MemoryContextSwitchTo(((ExprContext *) p1)->ecxt_per_tuple_memory);)
PG_LEAF(
	SiftStatus sift_f2s_pg_pred_match(int64 i0, int64 i1, int64 i2, int64 i3, void *p0, void *p1, void *p2,
									  void *p3, SiftErrBuf *error),
	SiftF2ScopeParts *p = (SiftF2ScopeParts *) p0;
	TupleTableSlot *sl = (TupleTableSlot *) p1;
	const SiftGranuleView *v = (const SiftGranuleView *) p2;
	const ColView *cv = (const ColView *) p3;
	int att = (int) i0;
	int lf = (int) i1;
	int ph = (int) i2;
	int row = (int) i3;
	Form_pg_attribute fa = TupleDescAttr(sl->tts_tupleDescriptor, att - 1);
	const SiftColDef *d = &p->store->schema->cols[lf];
	uint8 tag = cv->tag ? cv->tag[row] : 0;
	bool tbl = sift_f2s_is_table(p->store);
	bool ok;
	if (tbl && tag == SIFT_COLTAG_WIDE_BLOB) {
		uint32 ln = 0;
		const char *rf =
			v != NULL ? sift_granule_exc_payload(v, ph, row, &ln) : (ln = cv->xplen[row], cv->xpay[row]);
		sl->tts_values[att - 1] =
			p->store->host->read_wide_blob(p->rel, rf, ln, fa->atttypid, fa->attlen, CurrentMemoryContext);
		ok = true;
	} else {
		if (tag != 0 && d->type != SIFT_COLT_NUMERIC)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE),
							errmsg("invalid scope WHERE value in column: \"%s\"", NameStr(fa->attname))));
		ok = tbl ? sift_f2_table_datum(d, fa->atttypid, fa->attlen, p->store->headerless, cv, row,
									   CurrentMemoryContext, &sl->tts_values[att - 1])
			 : sift_col_def_datum_ok(d, sift_col_def_value_lanes(d))
				 ? sift_f2_index_datum(d, fa->atttypid, fa->attlen, fa->attbyval, cv, row, CurrentMemoryContext,
									   &sl->tts_values[att - 1])
				 : sift_f2_view_datum(d, cv, row, &sl->tts_values[att - 1], fa);
	} sl->tts_isnull[att - 1] = !ok;)
SiftStatus sift_f2s_pg_exec_store_virtual_tuple(void *p0, void *p1, void *p2, void *p3, uint64 *out_u1, SiftErrBuf *error) { SiftStatus status; SIFT_HOST_TRY(error, status) {
	ExecStoreVirtualTuple((TupleTableSlot *) p0);
	#ifdef SIFT_TESTING
	sift_f2_scope_note_qual();
	#endif
	(*out_u1) = ExecQual((ExprState *) p1, (ExprContext *) p2);
	MemoryContextSwitchTo((MemoryContext) p3);
	}
	SIFT_HOST_CATCH();
	return status;
}
PG_LEAF(SiftStatus sift_f2s_pg_chunk_open_col(int64 i0, void *p0, void *p1, int64 *out_i1, void **out_p2,
											  uint64 *out_u1, SiftErrBuf *error),
		SiftChunk *ch = (SiftChunk *) p1;
		sift_chunk_open_col((const SiftGranuleView *) p0, (int) i0, ch);
		(*out_u1) = ch->nrows;
		(*out_p2) = ch->exc != NULL ? (void *) sift_exc_entries(ch->exc) : NULL;
		(*out_i1) = ch->exc != NULL ? ch->exc->n_entries : 0;)
PG_LEAF(SiftStatus sift_f2s_pg_chunk_row_valid(void *p0, uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = sift_chunk_row_valid((const SiftChunk *) p0, (uint32) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_chunk_close(void *p0, SiftErrBuf *error), sift_chunk_close((SiftChunk *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_tuplesort_begin_datum(int64 i0, void **out_p0, SiftErrBuf *error), (*out_p0) = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, (int) i0, NULL, TUPLESORT_NONE);)
PG_LEAF(
	SiftStatus sift_f2s_pg_scope_note_map_sort_put(void *p0, void *p1, uint64 u1, SiftErrBuf *error),
	union {
		int32 align;
		char b[VARHDRSZ + sizeof(SiftScopeMapMeasure) + sizeof(uint64)];
	} r;
	SIFT_SCOPE_NOTE_MAP_SORT_PUT();
	SET_VARSIZE(r.b, sizeof(r.b));
	memcpy(VARDATA(r.b), p1, sizeof(SiftScopeMapMeasure));
	memcpy(VARDATA(r.b) + sizeof(SiftScopeMapMeasure), &u1, sizeof(uint64));
	tuplesort_putdatum((Tuplesortstate *) p0, PointerGetDatum(r.b), false);)
PG_LEAF(SiftStatus sift_f2s_pg_tuplesort_performsort(void *p0, SiftErrBuf *error), tuplesort_performsort((Tuplesortstate *) p0);)
PG_LEAF(
	SiftStatus sift_f2s_pg_tuplesort_getdatum(void *p0, void *p1, uint64 *out_u1, uint64 *out_u2,
											  SiftErrBuf *error),
	bool nl = false;
	Datum d = 0;
	(*out_u1) = tuplesort_getdatum((Tuplesortstate *) p0, true, false, &d, &nl, NULL);
	if ((*out_u1) != 0) {
		const char *b = VARDATA_ANY(DatumGetPointer(d));
		memcpy(p1, b, sizeof(SiftScopeMapMeasure));
		memcpy(&(*out_u2), b + sizeof(SiftScopeMapMeasure), sizeof(uint64));
	})
PG_LEAF(SiftStatus sift_f2s_pg_tuplesort_end(void *p0, SiftErrBuf *error), tuplesort_end((Tuplesortstate *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_ixscan_init2(int64 i0, int64 i1, int64 i2, void *p0, void *p1, void *p2, void *p3,
											SiftErrBuf *error),
		sift_ixscan_init2((SiftIxScan *) p0, (Relation) p1, (Relation) p2, (Snapshot) p3, (int) i0, (AttrNumber) i1,
						  (AttrNumber) i2);)
PG_LEAF(SiftStatus sift_f2s_pg_ixscan_rescan(void *p0, void *p1, SiftErrBuf *error), sift_ixscan_rescan((SiftIxScan *) p0, (ScanKey) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_ixscan_next(void *p0, uint64 *out_u1, uint64 *out_u2, uint64 *out_u3, uint64 *out_u4,
										   SiftErrBuf *error),
		Datum x = 0;
		Datum y = 0;
		bool nx = false;
		bool ny = false;
		(*out_u1) = sift_ixscan_next((SiftIxScan *) p0, &x, &nx, &y, &ny);
		(*out_u2) = (uint64) x;
		(*out_u3) = (uint64) y;
		(*out_u4) = (nx ? 1U : 0U) | (ny ? 2U : 0U);)
PG_LEAF(SiftStatus sift_f2s_pg_ixscan_end(void *p0, SiftErrBuf *error), sift_ixscan_end((SiftIxScan *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_key_eq_init(int64 i0, void *p0, uint64 u1, uint64 u2, uint64 u3, SiftErrBuf *error), sift_scope_key_eq_init((ScanKey) p0, (AttrNumber) i0, (Oid) u1, (Oid) u2, (Datum) u3);)
PG_LEAF(SiftStatus sift_f2s_pg_construct_array(int64 i0, int64 i1, int64 i2, void *p0, void *p1, uint64 u1,
											   uint64 u2, void **out_p2, SiftErrBuf *error),
		ScanKey sk = (ScanKey) p0;
		sk->sk_flags = SK_SEARCHARRAY;
		sk->sk_subtype = (Oid) u1;
		(*out_p2) = construct_array((Datum *) p1, (int) i0, (Oid) u1, (int) i1, u2 != 0, (char) i2);
		sk->sk_argument = PointerGetDatum((*out_p2));)
PG_LEAF(SiftStatus sift_f2s_pg_scope_key_datum(int64 i0, void *p0, uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = (uint64) sift_scope_key_datum((Oid) u1, (SiftKeyMap *) p0, i0);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_key_code(void *p0, uint64 u1, uint64 u2, int64 *out_i0, SiftErrBuf *error), (*out_i0) = sift_scope_key_code((Oid) u1, (SiftKeyMap *) p0, (Datum) u2);)
PG_LEAF(SiftStatus sift_f2s_pg_transaction_id_precedes(int64 i0, void *p0, uint64 u1, uint64 u2, uint64 *out_u4,
													   SiftErrBuf *error),
		Relation ix = (Relation) p0;
		const FormData_pg_index *i = ix->rd_index;
		(*out_u4) = ix->rd_rel->relam == BTREE_AM_OID && i->indisvalid && i->indisready &&
					i->indkey.values[0] == (AttrNumber) i0 && ix->rd_indcollation[0] == (Oid) u1 &&
					(!i->indcheckxmin ||
					 TransactionIdPrecedes(HeapTupleHeaderGetXmin(ix->rd_indextuple->t_data), TransactionXmin)) &&
					get_opcode(get_opfamily_member(ix->rd_opfamily[0], ix->rd_opcintype[0], ix->rd_opcintype[0],
												   BTEqualStrategyNumber)) == (Oid) u2;)
PG_LEAF(SiftStatus sift_f2s_pg_f2s_pred_with_nonnull(int64 i0, int64 i1, void *p0, void *p1, void *p2,
													 uint64 *out_u1, SiftErrBuf *error),
		List *ap = f2s_pred_with_nonnull((Relation) p0, (Relation) p1, (AttrNumber) i0, (AttrNumber) i1);
		List *bp = f2s_pred_with_nonnull((Relation) p0, (Relation) p2, (AttrNumber) i0, (AttrNumber) i1);
		(*out_u1) = predicate_implied_by(ap, bp, false) && predicate_implied_by(bp, ap, false);
		list_free_deep(ap);
		list_free_deep(bp);)
PG_LEAF(SiftStatus sift_f2s_pg_ix_att_pos(int64 i0, void *p0, int64 *out_i1, SiftErrBuf *error), (*out_i1) = sift_ix_att_pos((Relation) p0, (AttrNumber) i0);)
PG_LEAF(SiftStatus sift_f2s_pg_probe_key(void *p0, uint64 u1, SiftErrBuf *error), ((ScanKey) p0)->sk_argument = (Datum) u1;)
PG_LEAF(SiftStatus sift_f2s_pg_w5b_key_index(void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = ((const ScanKeyData *) p0)->sk_func.fn_oid;)
PG_LEAF(SiftStatus sift_f2s_pg_conn_probe_begin_on(int64 i0, void *p0, void *p1, void *p2, void *p3, void *p4,
												   void *p5, uint64 u1, uint64 u2, uint64 u3, SiftErrBuf *error),
		SiftConnProbe *pr = sift_conn_probe_begin_on(CurrentMemoryContext, (Relation) p0, (Oid) u1, (AttrNumber) i0,
													 (Snapshot) p1);
		SiftConnProbeScan sc;
		if (p2 != NULL)
			sift_conn_probe_codec(pr, (SiftKeyMap *) p2);
		sift_conn_pred_begin((SiftConnPred *) p3, (Oid) u2);
		sift_conn_probe_open(pr, &sc);
		sift_conn_probe_keys(pr, &sc, (const int64 *) p4, (uint32) u3, w5b_journal_row, p5);
		sift_conn_probe_close(&sc);
		sift_conn_pred_end((SiftConnPred *) p3);)
PG_LEAF(SiftStatus sift_f2s_pg_conn_pred_test(void *p0, void *p1, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = sift_conn_pred_test((SiftConnPred *) p0, (TupleTableSlot *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_slot_getattr(int64 i0, int64 i1, void *p0, uint64 *out_u1, uint64 *out_u2,
											uint64 *out_u3, uint64 *out_u4, uint64 *out_u5, SiftErrBuf *error),
		TupleTableSlot *sl = (TupleTableSlot *) p0;
		bool na = false;
		bool nb = false;
		(*out_u1) = (uint64) slot_getattr(sl, (int) i0, &na);
		(*out_u2) = (uint64) slot_getattr(sl, (int) i1, &nb);
		(*out_u3) = (na ? 1U : 0U) | (nb ? 2U : 0U);
		(*out_u4) = TupleDescAttr(sl->tts_tupleDescriptor, (int) i0 - 1)->atttypid;
		(*out_u5) = TupleDescAttr(sl->tts_tupleDescriptor, (int) i1 - 1)->atttypid;)
PG_LEAF(SiftStatus sift_f2s_pg_xlog_start(void *p0, void *p1, SiftErrBuf *error), *(SiftXlog *) p1 = sift_xlog_start((Relation) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_xlog_register(void *p0, void *p1, uint64 u1, void **out_p2, void **out_p3,
											 SiftErrBuf *error),
		SiftXlog *x = (SiftXlog *) p0;
		(*out_p2) = sift_xlog_register(x, sift_blk_read((Relation) p1, (BlockNumber) u1, SIFT_BUF_LOCK_EXCLUSIVE),
									   0);
		(*out_p3) = BufferGetPage(x->buf[x->n - 1]);)
PG_LEAF(SiftStatus sift_f2s_pg_page_expect(void *p0, void *p1, void *p2, uint64 u1, uint64 u2, SiftErrBuf *error), const SiftPart *pt = (const SiftPart *) p2;
	sift_page_expect((Relation) p0, (Page) p1, (BlockNumber) u1, (uint16) u2, pt->hdr.part_gen, pt->hdr.part_id);)
PG_LEAF(SiftStatus sift_f2s_pg_page_sum_ok(void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = sift_page_sum_ok((Page) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_page_seal(void *p0, SiftErrBuf *error), sift_page_seal((Page) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_xlog_done(void *p0, SiftErrBuf *error), sift_xlog_done(p0);)
PG_LEAF(SiftStatus sift_f2s_pg_xlog_catch_release(void *p0, uint64 u1, SiftErrBuf *error), sift_xlog_catch_release(p0, (uint32) u1, InvalidBuffer);)
PG_LEAF(SiftStatus sift_f2s_pg_part_page_block(void *p0, uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = sift_part_page_block((const SiftPart *) p0, (uint32) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_page_get_data(void *p0, void **out_p1, uint64 *out_u1, SiftErrBuf *error),
		(*out_p1) = SiftPageGetData((Page) p0);
		(*out_u1) = SiftPageGetUsed((Page) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_buffer_get_block_number(int64 i0, void *p0, void **out_p1, void **out_p2,
													   uint64 *out_u1, SiftErrBuf *error),
		SiftXlog *x = (SiftXlog *) p0;
		int idx = (int) i0;
		(*out_u1) = BufferGetBlockNumber(x->buf[idx]);
		(*out_p1) = x->page[idx];
		(*out_p2) = BufferGetPage(x->buf[idx]);)
SiftStatus sift_f2s_pg_mem_allocset_create(void *p0, uint64 u1, uint64 u2, uint64 u3, SiftErrBuf *error) { SiftStatus status; SIFT_HOST_TRY(error, status) {
	#ifdef SIFT_TESTING
		MemoryContext vcx = sift_mem_allocset_create(CurrentMemoryContext, "sift fast_flip crc verify");
		MemoryContext ocx = MemoryContextSwitchTo(vcx);
		uint64 vl = 0;
		void *vb = sift_part_read_section((Relation) p0, sift_part_open((Relation) p0, (BlockNumber) u1, u2, 0),
										  SEC_SCOPE_HDR, &vl);
		SIFT_INVARIANT(vb != NULL && vl == u3, "in-place fast_flip: full-section CRC32C verification failed");
		MemoryContextSwitchTo(ocx);
		MemoryContextDelete(vcx);
	#endif
	}
	SIFT_HOST_CATCH();
	return status;
}

uint64 sift_pdl_vacuum_info(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const IndexVacuumInfo *vi = p0;

	memcpy(o,
		   (uint64[3]){(uintptr_t) vi->index, (uintptr_t) vi->heaprel,
					   (vi->report_progress ? 1U : 0U) | (vi->analyze_only ? 2U : 0U)},
		   24);
	return 0;
}
uint64 sift_pdl_vacuum_result(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	IndexBulkDeleteResult *st = (IndexBulkDeleteResult *) p0;

	st->num_pages = (BlockNumber) o[0];
	st->num_index_tuples = (double) o[1];
	st->estimated_count = true;
	return 0;
}
uint64 sift_pdl_build_result(const void *p0, uintptr_t p1) { ((IndexBuildResult *) p0)->heap_tuples = -1.0;
	((IndexBuildResult *) p0)->index_tuples = (double) p1;
	return 0;
}
uint64 sift_pdl_ddl_stmt(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const Node *n = p0;

	if (IsA(n, CreateStmt) && ((const CreateStmt *) n)->partbound != NULL) {
		o[0] = (uintptr_t) ((const CreateStmt *) n)->relation;
		return 1;
	}
	if (IsA(n, AlterTableStmt)) {
		const AlterTableStmt *al = (const AlterTableStmt *) n;

		memcpy(o, (uint64[3]){(uintptr_t) al->cmds, (uintptr_t) al->relation, al->objtype == OBJECT_INDEX}, 24);
		return 2;
	}
	return 0;
}
uint64 sift_pdl_partition_cmd(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const AlterTableCmd *c = p0;

	if (c->subtype == AT_AttachPartition || c->subtype == AT_DetachPartition ||
		c->subtype == AT_DetachPartitionFinalize)
	{
		o[0] = (uintptr_t) castNode(PartitionCmd, c->def)->name;
		return c->subtype == AT_AttachPartition ? 1 : 2;
	}
	return 0;
}
int32 sift_pdl_error_code(const void *p0) { return ((const ErrorData *) p0)->sqlerrcode; }
uint64 sift_pdl_check_lag(const void *p0) { return ((const StatusRow *) p0)->check_derived_lag; }
uint64 sift_pdl_leader(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const SiftParLeader *l = p0;

	memcpy(o,
		   (uint64[5]){(uintptr_t) l->shared, (uintptr_t) l->parts, (uintptr_t) l->pcxt,
					   (uintptr_t) (l->pcxt ? l->pcxt->seg : NULL),
					   l->pcxt ? (uint64) l->pcxt->nworkers_launched : 0},
		   40);
	return 0;
}
uint64 sift_pdl_worker(const void *p0, const void *p1) {
	uint64 *o = (uint64 *) p1;
	const SiftParWorker *w = p0;

	memcpy(o,
		   (uint64[6]){(uintptr_t) w->shared, (uintptr_t) w->parts, (uintptr_t) w->heap, (uintptr_t) w->index,
					   (uintptr_t) w->snapshot, w->restored},
		   48);
	return 0;
}
uint64 sift_pdl_worker_heap(const void *p0, const void *p1) { ((SiftParWorker *) p0)->heaplock = AccessShareLock;
	((SiftParWorker *) p0)->heap = (Relation) p1;
	return 0;
}
int32 sift_pdl_store_natts(const void *p0) { return ((const SiftF2Store *) p0)->natts; }
const int32 * sift_pdl_store_first(const void *p0) { return ((const SiftF2Store *) p0)->att_first; }
uint64 sift_pdl_store_ncols(const void *p0) { return (uint64) (int64) ((const SiftF2Store *) p0)->ncols; }
int32 sift_pdl_store_nkey(const void *p0) { return ((const SiftF2Store *) p0)->nkey; }
const uint8 * sift_pdl_store_sort(const void *p0) { return ((const SiftF2Store *) p0)->spec.sort_flags; }
const uint16 * sift_pdl_store_keys(const void *p0) { return ((const SiftF2Store *) p0)->key_cols; }
uint32 sift_pdl_schema_hash(const void *p0) { return ((const SiftF2Store *) p0)->schema_hash; }
uint64 sift_pdl_schema(const void *p0) { return (uintptr_t) ((const SiftF2Store *) p0)->schema; }
size_t sift_pdl_worker_size(void) { return sizeof(SiftParWorker); }
