/*
 * host_pg/f2_scope_pg_b.c - Thin PG C-API leaf dispatcher (Part B): catalog,
 * locks, snapshots, granule/part-read/col-delta/keystore/rowbuf, predicate
 * executor, tuplesort, ixscan, conn_probe, and fast-flip xlog leaves for
 * `sift-ffi::f2b_scope_ffi`.
 */
#include "postgres.h"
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

#include "col/api/predicate.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/l0/stage.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/part/vis.h"
#include "col/f2/pred/pred.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/f2b_hooks_int.h"
#include "col/f2/scope/f2b_rs_ffi.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/xstats.h"
#include "col/f2/store/jsonb_path.h"
#include "col/f2/store/ops_int.h"
#include "col/f2/store/schema.h"
#include "col/f2/tier/host.h"
#include "col/f2/vacuum/run.h"
#include "col/granule/filter.h"
#include "col/granule/part/int.h"
#include "col/ixscan.h"
#include "col/keystore/keystore.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/f2/manifest/tail.h"
#include "core/inspect.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/par/pool.h"
#include "core/parbuild.h"
#include "core/subxact.h"
#include "core/u64set.h"
#include "core/xid_cache.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/scope/storage.h"
#include "utils/wait_event.h"
#include "host_pg/ffi_pg.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/io.h"
#include "table/f2/tbl.h"

typedef struct F2ScopeArgs
{
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
} F2ScopeArgs;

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
extern SiftStatus sift_f2s_pg_op_b(uint32 op, F2ScopeArgs *a, SiftErrBuf *err);

static bool
pg_settled_rec_cb(void *ctx, TransactionId xmin, CommandId cid pg_attribute_unused())
{
	return sift_xid_horizon_status(ctx, xmin) == SIFT_H_COMMITTED_OLD;
}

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

static bool
w5b_journal_row(void *arg, TupleTableSlot *slot)
{
	return sift_rs_f2b_journal_row_cb(arg, slot);
}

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
	if (!CheckRelationOidLockedByMe(heap_oid, AccessShareLock, true))
	{
		if (!ConditionalLockRelationOid(heap_oid, AccessShareLock))
			return false;
		locked = true;
	}
	heap = try_relation_open(heap_oid, NoLock);
	if (heap == NULL && locked)
	{
		UnlockRelationOid(heap_oid, AccessShareLock);
		locked = false;
	}
	*heap_out = heap;
	*locked_out = locked;
	return true;
}

static List *
f2s_pred_with_nonnull(Relation rel, Relation ix, AttrNumber key, AttrNumber cover)
{
	List	   *pred = RelationGetIndexPredicate(ix);
	AttrNumber	atts[2] = {key, cover};

	if (atts[0] > 0)
	{
		Form_pg_attribute f = TupleDescAttr(rel->rd_att, atts[0] - 1);
		NullTest   *nt = makeNode(NullTest);

		nt->arg = (Expr *) makeVar(1, atts[0], f->atttypid, f->atttypmod, f->attcollation, 0);
		nt->nulltesttype = IS_NOT_NULL;
		nt->location = -1;
		pred = lappend(pred, nt);
	}
	if (atts[1] > 0)
	{
		Form_pg_attribute f = TupleDescAttr(rel->rd_att, atts[1] - 1);
		NullTest   *nt = makeNode(NullTest);

		nt->arg = (Expr *) makeVar(1, atts[1], f->atttypid, f->atttypmod, f->attcollation, 0);
		nt->nulltesttype = IS_NOT_NULL;
		nt->location = -1;
		pred = lappend(pred, nt);
	}
	return pred;
}

static void
f2s_op_b_cat(uint32 op, uint64 s, F2ScopeArgs *a)
{
	if (op == 0)
	{
		if (s == 0)
			a->p[1] = ((Relation) a->p[0])->rd_index == NULL ? a->p[0] : table_open(sift_scope_fact_oid((Relation) a->p[0]), AccessShareLock);
		else if (s == 1)
			a->p[1] = f2s_table_open_fact_nowait((Relation) a->p[0]);
		else if (s == 2)
		{
			Oid			hoid = InvalidOid;
			Relation	heap = NULL;
			bool		locked = false;

			(void) f2s_lock_heap_nowait((Relation) a->p[0], &hoid, &heap, &locked);
			a->u[1] = hoid;
			a->p[1] = heap;
			a->u[2] = locked;
		}
		else if (s == 7)
			a->u[1] = sift_scope_fact_oid((Relation) a->p[0]);
		else
			a->p[0] = s == 3 ? table_open(sift_rel_must_exist((Oid) a->u[1]), AccessShareLock)
				: s == 4 ? try_relation_open((Oid) a->u[1], NoLock)
				: s == 5 ? index_open((Oid) a->u[1], AccessShareLock)
				: s == 6 ? sift_try_index_open_nowait((Oid) a->u[1], AccessShareLock, NULL)
				: relation_open((Oid) a->u[1], AccessShareLock);
	}
	else if (op == 1)
	{
		if (s <= 4)
			a->u[2] = s == 0 ? (uint64) f2s_lock_oid_nowait((Oid) a->u[1])
				: s == 1 ? (uint64) sift_conn_relation_oid((Oid) a->u[1], (const char *) a->p[0], (const char *) a->p[1], NoLock, true)
				: s == 2 ? (uint64) sift_relid_relam((Oid) a->u[1])
				: s == 3 ? (uint64) sift_derived_base_oid((Relation) a->p[0], (Oid) a->u[1])
				: (uint64) sift_am_oid_is_derived(get_rel_relam((Oid) a->u[1]));
		else if (s == 5)
		{
			const char *opt = sift_list_lookup_option((Relation) a->p[0]);

			a->p[1] = opt != NULL ? (void *) sift_list_lookup_parse(opt, "") : NULL;
		}
		else if (s == 6)
			a->p[1] = RelationGetIndexList((Relation) a->p[0]);
		else if (s == 7)
		{
			const SiftCatalog *cat = sift_catalog();

			*a = (F2ScopeArgs) {.u = {7, cat->scope_am, cat->preagg_am, cat->col_am, cat->tbl_am}};
		}
	}
	else if (op == 2)
	{
		if (s <= 2)
			a->p[1] = s == 0 ? (void *) RelationGetIndexPredicate((Relation) a->p[0])
				: s == 1 ? (void *) RelationGetIndexExpressions((Relation) a->p[0])
				: (void *) pull_var_clause((Node *) a->p[0], 0);
		else if (s == 3)
			a->u[1] = predicate_implied_by((List *) a->p[0], (List *) a->p[1], false);
		else if (s == 4)
			a->u[1] = sift_derived_predicate_ok((List *) a->p[0], false);
		else if (s == 5)
		{
			sift_scope_resolve((Relation) a->p[0], (Relation) a->p[1], false, a->u[1] != 0 ? SIFT_JOURNAL_EMPTY : SIFT_JOURNAL_PLAIN);
			sift_scope_start((Relation) a->p[0], (Relation) a->p[1], true);
		}
		else if (s == 6)
			sift_scope_journals_validate();
		else if (s == 7)
			sift_scope_keystores((Relation) a->p[0], (Relation) a->p[1]);
		else if (s == 8)
			a->i[1] = (int32) sift_scope_take((Relation) a->p[0], (int) a->i[0], (Snapshot) a->p[1], (SiftConnStamp *) a->p[2]);
		else if (s == 9)
			a->i[1] = (int32) sift_scope_vouch((Relation) a->p[0], (int) a->i[0], (const SiftConnStamp *) a->p[1], (Snapshot) a->p[2]);
		else if (s == 10)
			a->i[1] = (int32) sift_scope_changed((Relation) a->p[0], (int) a->i[0], (const SiftConnStamp *) a->p[1],
												 (Snapshot) a->p[2], (uint32) a->u[1], (const int64 *) a->p[3],
												 (uint32) a->u[2], (SiftKeyMap *) a->p[4], (SiftConnKeys *) a->p[5]);
		else if (s == 11)
			a->u[1] = sift_scope_has_journal((Relation) a->p[0], (int) a->i[0]);
		else if (s >= 12)
		{
			Relation	rel = NULL;
			AttrNumber	ca = 0;
			AttrNumber	cb = 0;

			if (s == 12)
				sift_scope_relation((Relation) a->p[0], (Relation) a->p[1], (const SiftScopeSpec *) a->p[2], &rel, &ca, &cb);
			else if (s == 13)
				a->u[1] = sift_scope_relation_index((Relation) a->p[0], (Relation) a->p[1], (const SiftScopeSpec *) a->p[2], &rel, &ca, &cb);
			else
				a->u[1] = sift_scope_hop_index((Relation) a->p[0], (Relation) a->p[1], (const SiftScopeSpec *) a->p[2], (int) a->i[0], &rel, &ca, &cb);
			a->p[3] = rel;
			a->i[1] = ca;
			a->i[2] = cb;
		}
	}
	else if (op == 3)
	{
		if (s == 0)
			*(List **) a->p[0] = lappend_int(*(List **) a->p[0], (int) a->i[0]);
		else if (s == 1)
			*(List **) a->p[0] = lappend(*(List **) a->p[0], a->p[1]);
		else if (s == 2)
			*(List **) a->p[0] = lappend_oid(*(List **) a->p[0], (Oid) a->u[1]);
		else if (s == 3)
		{
			List	   *out = NIL;

			a->u[1] = SplitIdentifierString(pstrdup((const char *) a->p[0]), ',', &out);
			a->p[1] = out;
		}
	}
	else if (op == 4)
	{
		if (s == 4)
		{
			Snapshot	sn = sift_vacuum_maint_snap(true);

			a->p[0] = a->u[1] != 0 && sn != NULL ? RegisterSnapshot(sn) : sn;
		}
		else
			a->p[0] = s == 0 ? (IsInParallelMode() ? (ActiveSnapshotSet() ? RegisterSnapshot(GetActiveSnapshot()) : NULL) : RegisterSnapshot(GetLatestSnapshot()))
				: s == 1 ? GetLatestSnapshot()
				: s == 2 ? RegisterSnapshot(GetLatestSnapshot())
				: RegisterSnapshot(GetTransactionSnapshot());
	}
	else if (op == 5)
	{
		if (s == 0)
		{
			Relation	base = (Relation) a->p[0];
			Snapshot	snap = (Snapshot) a->p[1];

			if (base->rd_index == NULL)
				a->i[0] = sift_stage_has_pending(base) ? SIFT_SCOPE_STAGED : SIFT_SCOPE_READY;
			else if (sift_col_rel(base)->stale)
				a->i[0] = SIFT_SCOPE_STALE;
			else
			{
				Relation	h = table_open(sift_rel_must_exist(base->rd_index->indrelid), AccessShareLock);
				SiftScopeReadiness st = sift_f2_track_readiness(base, h, snap);

				table_close(h, AccessShareLock);
				if (st != SIFT_SCOPE_READY)
					a->i[0] = st;
				else if (sift_stage_rows(base) > 0)
					a->i[0] = SIFT_SCOPE_STAGED;
				else
				{
					int			ns = 0;

					(void) sift_stage_dead(base, snap, &ns);
					a->i[0] = ns != 0 ? SIFT_SCOPE_STAGED : SIFT_SCOPE_READY;
				}
			}
		}
		else if (s == 1)
			sift_derived_request_delayed((Relation) a->p[0]);
		else if (s == 2)
			a->u[1] != 0 ? sift_tbl_f2_fold_col_deltas((Relation) a->p[0], "build a scope index on") : sift_tbl_f2_flush_all_slabs((Relation) a->p[0]);
	}
}

static void
f2s_op_b_storage(uint32 op, uint64 s, F2ScopeArgs *a)
{
	if (op == 16)
	{
		if (s == 0)
			a->p[2] = (void *) sift_part_granule_dir((Relation) a->p[0], (SiftPart *) a->p[1]);
		else if (s == 1)
			a->p[4] = sift_part_read_granule_cols((Relation) a->p[0], (SiftPart *) a->p[1], (uint32) a->u[1], (const bool *) a->p[2], (SiftGranuleDesc *) a->p[3]);
		else if (s == 2)
			sift_part_read_granule_into((Relation) a->p[0], (SiftPart *) a->p[1], (uint32) a->u[1], (const bool *) a->p[2], (const SiftGranuleDesc *) a->p[3], (char *) a->p[4]);
		else if (s == 3)
			sift_part_read_ranges((Relation) a->p[0], (SiftPart *) a->p[1], (const SiftByteRange *) a->p[2], (int) a->i[0], (char *) a->p[3], SIFT_IOS_MAINT_SEQ);
		else if (s == 4)
			a->u[2] = sift_part_read_nonnull_rows((Relation) a->p[0], (SiftPart *) a->p[1], (const SiftGranuleDesc *) a->p[2], (int) a->i[0], (uint16 *) a->p[3], (uint32) a->u[1]);
		else if (s == 5)
			a->p[3] = sift_part_read_vers((Relation) a->p[0], (SiftPart *) a->p[1], (const SiftGranuleDesc *) a->p[2], (uint32) a->u[1]);
		else if (s == 6)
		{
			int			n = 0;

			a->p[2] = sift_part_read_tstride((Relation) a->p[0], (SiftPart *) a->p[1], (uint32) a->u[1], &n);
			a->i[0] = n;
		}
		else if (s == 7)
			a->p[3] = sift_part_read_tids((Relation) a->p[0], (SiftPart *) a->p[1], (const SiftGranuleDesc *) a->p[2], (uint32) a->u[1]);
		else if (s == 8)
			a->p[2] = (void *) sift_part_dict_load((Relation) a->p[0], (SiftPart *) a->p[1], (int) a->i[0], SIFT_DICT_KIND_STR);
		else if (s == 9)
			sift_tier_host_prime((Relation) a->p[0], (const SiftPartDesc *const *) a->p[1], (int) a->i[0]);
	}
	else if (op == 17)
	{
		if (s == 0)
			*(SiftGranuleView *) a->p[4] = sift_granule_open_part((Relation) a->p[0], (SiftPart *) a->p[1], (const char *) a->p[2], (uint32) a->u[1], (const SiftGranuleDesc *) a->p[3]);
		else if (s == 1)
			sift_granule_tids((const SiftGranuleView *) a->p[0], (uint64 *) a->p[1]);
		else if (s == 2)
			sift_granule_ints((const SiftGranuleView *) a->p[0], (int) a->i[0], (int64 *) a->p[1], (bool *) a->p[2]);
		else if (s == 3)
			sift_granule_f8((const SiftGranuleView *) a->p[0], (int) a->i[0], (double *) a->p[1], (bool *) a->p[2]);
		else if (s == 4)
			sift_granule_strs((const SiftGranuleView *) a->p[0], (int) a->i[0], (SiftStrCell *) a->p[1]);
		else if (s == 5)
			a->u[1] = sift_granule_str_codes((const SiftGranuleView *) a->p[0], (int) a->i[0], (uint32 *) a->p[1], (bool *) a->p[2], (SiftGranuleDict *) a->p[3]);
		else if (s == 6)
			sift_granule_point_strs((const SiftGranuleView *) a->p[0], (int) a->i[0], (const uint16 *) a->p[1], (uint16) a->u[1], (SiftStrCell *) a->p[2]);
		else if (s == 7)
			sift_granule_point_ints((const SiftGranuleView *) a->p[0], (int) a->i[0], (const uint16 *) a->p[1], (uint16) a->u[1], (int64 *) a->p[2], (bool *) a->p[3]);
		else if (s == 8)
			sift_granule_point_f8((const SiftGranuleView *) a->p[0], (int) a->i[0], (const uint16 *) a->p[1], (uint16) a->u[1], (double *) a->p[2], (bool *) a->p[3]);
		else if (s == 9)
			sift_granule_tags((const SiftGranuleView *) a->p[0], (int) a->i[0], (uint8 *) a->p[1]);
		else if (s == 10)
			a->p[3] = ((const SiftF2Store *) a->p[0])->host->build_col_map != NULL
				? ((const SiftF2Store *) a->p[0])->host->build_col_map((const SiftF2Store *) a->p[0], (Relation) a->p[1], (SiftPart *) a->p[2], CurrentMemoryContext) : NULL;
		else if (s == 11)
			a->u[1] = sift_derived_part_id((Relation) a->p[0]);
		else if (s == 12)
		{
			const SiftPreaggPart *pp = (const SiftPreaggPart *) a->p[0];
			const SiftPreaggGroupHdr *grp = sift_pag_group(&pp->cube[(int) a->i[0]], (const char *) a->p[1], (uint32) a->u[1]);

			a->p[2] = (void *) grp;
			a->u[2] = grp->row_count;
			a->u[3] = grp->dim_null_mask;
			a->i[1] = grp->keys[0];
		}
		else if (s == 13)
			a->u[1] = sift_pag_measure(&((const SiftPreaggPart *) a->p[0])->cube[(int) a->i[0]], (const SiftPreaggGroupHdr *) a->p[1], (int) a->i[1])->flags;
		else if (s == 14)
		{
			const SiftPartDict *dt = (const SiftPartDict *) a->p[1];
			const SiftDictPredCache *dc = dt != NULL ? sift_dict_pred_prepare((const SiftColPred *) a->p[0], dt->n, dt->off, dt->bytes) : NULL;

			a->p[2] = (void *) dc;
			a->u[1] = dc != NULL ? (uint64) dc->n_matches : UINT64_MAX;
		}
		else if (s == 15)
			a->p[1] = (void *) (a->u[1] != 0 ? sift_pdel_idx_build((const uint64 *) a->p[0], (int) a->i[0]) : sift_pdel_idx_chain((const uint64 *) a->p[0], (int) a->i[0], NULL));
	}
	else if (op == 20)
	{
		if (s == 0)
		{
			SiftColDeltaDiskReader disk = {.rel = (Relation) a->p[0], .part_id = (uint32) a->u[1], .snap_manifest_ver = a->u[2]};

			a->u[3] = sift_col_delta_data_head(&disk, (const SiftPartTailView *) a->p[1]);
		}
		else if (s == 1)
		{
			SiftColDeltaDiskReader disk = {.rel = (Relation) a->p[0], .part_id = (uint32) a->u[1], .snap_manifest_ver = a->u[2]};
			SiftColDeltaPageReader rdr = sift_col_delta_disk_reader(&disk);
			PGAlignedBlock page;
			BlockNumber blk = (BlockNumber) a->u[3];
			const char *why = rdr.read(rdr.ctx, blk, page.data);
			const SiftColDeltaPageData *h = sift_col_delta_page_hdr(page.data);

			if (why == NULL)
				why = sift_col_delta_page_check(page.data);
			if (why != NULL)
				SIFT_CORRUPT((Relation) a->p[0], "%s (block %u).", why, blk);
			a->u[4] = U64FromFullTransactionId(h->min_xid);
			a->u[5] = U64FromFullTransactionId(h->max_xid);
			a->u[6] = h->attnum_bloom;
			a->u[7] = h->prev_blk;
		}
		else if (s == 2)
		{
			SiftXidHorizonCache *now = palloc(sizeof(*now));
			SiftColDeltaOps ops;
			const char *why = NULL;

			sift_xid_horizon_init(now, FullTransactionIdFromU64(a->u[3]));
			sift_col_delta_ops_make(&ops, now, pg_settled_rec_cb);
			a->p[2] = sift_col_delta_build_part_map((SiftColDeltaChain *) a->p[1], a->u[1], (uint32) a->u[2], &ops, &why, NULL);
			pfree(now);
			if (why != NULL)
				SIFT_SEG_CORRUPT((Relation) a->p[0], a->u[1], "%s", why);
		}
		else if (s == 3)
		{
			const SiftColDeltaPatch *pt = sift_col_delta_patch_next((SiftColDeltaPatchIter *) a->p[0]);

			a->p[1] = (void *) pt;
			if (pt != NULL)
			{
				a->i[0] = pt->attnum;
				a->u[1] = pt->row_ordinal;
				a->u[2] = pt->flags;
				a->u[3] = sift_col_delta_patch_bits(pt);
			}
		}
		else if (s == 4)
			a->p[6] = sift_cdi_snapshot_map((SiftDeltaPart) {(Relation) a->p[0], (const SiftPartitionEntry *) a->p[1], (const SiftPartTailView *) a->p[2], a->u[1], (SiftPart *) a->p[3], (SiftXidCache *) a->p[4], NULL});
		else if (s == 5)
		{
			SiftF2ScopeParts *p = (SiftF2ScopeParts *) a->p[0];
			SiftDeltaReader *rdr = (SiftDeltaReader *) a->p[3];
			int			k = (int) a->i[0];
			SiftColDeltaMapObserver obs = {.before_release = pg_map_peak_cb, .arg = a->p[2], .pages_read = sift_scope_xs_on ? &sift_scope_xs.delta.pages : NULL};

			*rdr = (SiftDeltaReader) {.snapshot = p->snap};
			sift_f2_delta_ops.open(rdr, &(SiftDeltaPart) {p->rel, &p->mr.entries[k], &p->tails[k], p->mr.version, (SiftPart *) a->p[1], &p->xc, &obs});
			a->p[4] = (void *) rdr->source;
		}
		else if (s == 6)
			a->p[1] = (void *) sift_f2_delta_ops.next((SiftDeltaReader *) a->p[0]);
		else if (s == 7)
			a->u[2] = sift_col_delta_page_hdr(sift_col_delta_chain_page((const SiftColDeltaChain *) a->p[0], (int) a->i[0]))->attnum_bloom;
		else if (s == 8)
		{
			const SiftCell c = sift_rowbuf_cell((const SiftRowBuf *) a->p[0], (int) a->i[0], (int) a->i[1]);
			char	   *cp = c.s != NULL && !c.isnull ? memcpy(palloc(c.slen + 1), c.s, c.slen) : NULL;

			if (cp != NULL)
				cp[c.slen] = '\0';
			*(SiftF2ScopeCell *) a->p[1] = (SiftF2ScopeCell) {.i = c.i, .f = c.f, .s = cp, .len = c.slen, .isnull = c.isnull, .tag = c.tag};
		}
		else if (s == 9)
		{
			SiftKeyStore *ks = sift_keystore_open((Oid) a->u[1], AccessShareLock);

			sift_keystore_refresh(ks);
			a->p[0] = ks;
		}
		else if (s == 10)
			sift_keystore_close((SiftKeyStore *) a->p[0]);
		else if (s == 11)
		{
			uint32		len = 0;

			a->p[2] = (void *) (a->i[0] < 0 ? sift_keymap_bytes((SiftKeyMap *) a->p[0], a->i[0], &len) : sift_keystore_string((SiftKeyStore *) a->p[1], (uint32) a->i[0], &len));
			a->u[1] = len;
		}
		else if (s == 12)
		{
			int64		code = 0;

			a->u[2] = (code = sift_keystore_find_code((SiftKeyStore *) a->p[1], (const char *) a->p[2], (uint32) a->u[1])) >= 0 ||
				sift_keymap_find_bytes((SiftKeyMap *) a->p[0], (const char *) a->p[2], (uint32) a->u[1], &code);
			a->i[0] = code;
		}
		else if (s == 13)
			a->u[3] = sift_keystore_word_codes((SiftKeyStore *) a->p[0], (const int64 *) a->p[1], (uint32) a->u[1], (int64 **) a->p[2], (uint32 *) a->p[3], (uint32 *) a->p[4], (bool *) a->p[5], (uint32) a->u[2]);
		else if (s == 14)
			a->u[1] = sift_keystore_find((Relation) a->p[0], (AttrNumber) a->i[0]);
		else if (s == 15)
			a->u[2] = sift_cdict_intern((SiftCDict *) a->p[0], (const char *) a->p[1], (uint32) a->u[1]);
		else if (s == 16)
			sift_pair_iter_close((SiftPairIter *) a->p[0]);
		else if (s == 17)
		{
			uint32		cap = (uint32) a->u[1];

			a->p[0] = sift_scope_grow_array(a->p[0], &cap, (Size) a->u[2], (const char *) a->p[1]);
			a->u[1] = cap;
		}
	}
}

static void
f2s_op_b_exec(uint32 op, uint64 s, F2ScopeArgs *a)
{
	if (op == 36)
	{
		if (s == 0)
		{
			const List *pred = (const List *) a->p[0];

			if (list_length(pred) == 1 && IsA(linitial(pred), NullTest))
			{
				NullTest   *t = linitial_node(NullTest, pred);

				if (!t->argisrow && IsA(t->arg, Var))
				{
					a->u[1] = 1;
					a->i[0] = ((Var *) t->arg)->varattno;
					a->u[2] = t->nulltesttype == IS_NULL;
				}
			}
		}
		else if (s == 1)
		{
			EState	   *es = CreateExecutorState();
			MemoryContextCallback *cb = palloc_object(MemoryContextCallback);

			MemoryContextSetParent(es->es_query_cxt, NULL);
			*cb = (MemoryContextCallback) {.func = pg_pred_free, .arg = es};
			MemoryContextRegisterResetCallback(CurrentMemoryContext, cb);
			a->p[2] = es;
			a->p[3] = ExecPrepareQual((List *) a->p[0], es);
			a->p[4] = GetPerTupleExprContext(es);
			a->p[5] = ExecInitExtraTupleSlot(es, CreateTupleDescCopy((TupleDesc) a->p[1]), &TTSOpsVirtual);
			((ExprContext *) a->p[4])->ecxt_scantuple = (TupleTableSlot *) a->p[5];
		}
		else if (s == 2)
		{
			ExecClearTuple((TupleTableSlot *) a->p[0]);
			ResetExprContext((ExprContext *) a->p[1]);
			a->p[2] = MemoryContextSwitchTo(((ExprContext *) a->p[1])->ecxt_per_tuple_memory);
		}
		else if (s == 3)
		{
			SiftF2ScopeParts *p = (SiftF2ScopeParts *) a->p[0];
			TupleTableSlot *sl = (TupleTableSlot *) a->p[1];
			const SiftGranuleView *v = (const SiftGranuleView *) a->p[2];
			const ColView *cv = (const ColView *) a->p[3];
			int			att = (int) a->i[0];
			int			lf = (int) a->i[1];
			int			ph = (int) a->i[2];
			int			row = (int) a->i[3];
			Form_pg_attribute fa = TupleDescAttr(sl->tts_tupleDescriptor, att - 1);
			const SiftColDef *d = &p->store->schema->cols[lf];
			uint8		tag = cv->tag ? cv->tag[row] : 0;
			bool		tbl = sift_f2s_is_table(p->store);
			bool		ok;

			if (tbl && tag == SIFT_COLTAG_WIDE_BLOB)
			{
				uint32		ln = 0;
				const char *rf = v != NULL ? sift_granule_exc_payload(v, ph, row, &ln) : (ln = cv->xplen[row], cv->xpay[row]);

				sl->tts_values[att - 1] = p->store->host->read_wide_blob(p->rel, rf, ln, fa->atttypid, fa->attlen, CurrentMemoryContext);
				ok = true;
			}
			else
			{
				if (tag != 0 && d->type != SIFT_COLT_NUMERIC)
					ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid scope WHERE value in column: \"%s\"", NameStr(fa->attname))));
				ok = tbl ? sift_f2_table_datum(d, fa->atttypid, fa->attlen, p->store->headerless, cv, row, CurrentMemoryContext, &sl->tts_values[att - 1])
					: sift_col_def_datum_ok(d, sift_col_def_value_lanes(d)) ? sift_f2_index_datum(d, fa->atttypid, fa->attlen, fa->attbyval, cv, row, CurrentMemoryContext, &sl->tts_values[att - 1])
					: sift_f2_view_datum(d, cv, row, &sl->tts_values[att - 1], fa);
			}
			sl->tts_isnull[att - 1] = !ok;
		}
		else if (s == 4)
		{
			ExecStoreVirtualTuple((TupleTableSlot *) a->p[0]);
#ifdef SIFT_TESTING
			sift_f2_scope_note_qual();
#endif
			a->u[1] = ExecQual((ExprState *) a->p[1], (ExprContext *) a->p[2]);
			MemoryContextSwitchTo((MemoryContext) a->p[3]);
		}
		else if (s == 5)
		{
			SiftChunk  *ch = (SiftChunk *) a->p[1];

			sift_chunk_open_col((const SiftGranuleView *) a->p[0], (int) a->i[0], ch);
			a->u[1] = ch->nrows;
			a->p[2] = ch->exc != NULL ? (void *) sift_exc_entries(ch->exc) : NULL;
			a->i[1] = ch->exc != NULL ? ch->exc->n_entries : 0;
		}
		else if (s == 6)
			a->u[2] = sift_chunk_row_valid((const SiftChunk *) a->p[0], (uint32) a->u[1]);
		else if (s == 7)
			sift_chunk_close((SiftChunk *) a->p[0]);
	}
	else if (op == 37)
	{
		if (s == 0)
			a->p[0] = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, (int) a->i[0], NULL, TUPLESORT_NONE);
		else if (s == 1)
		{
			union
			{
				int32		align;
				char		b[VARHDRSZ + sizeof(SiftScopeMapMeasure) + sizeof(uint64)];
			}			r;

			SIFT_SCOPE_NOTE_MAP_SORT_PUT();
			SET_VARSIZE(r.b, sizeof(r.b));
			memcpy(VARDATA(r.b), a->p[1], sizeof(SiftScopeMapMeasure));
			memcpy(VARDATA(r.b) + sizeof(SiftScopeMapMeasure), &a->u[1], sizeof(uint64));
			tuplesort_putdatum((Tuplesortstate *) a->p[0], PointerGetDatum(r.b), false);
		}
		else if (s == 2)
			tuplesort_performsort((Tuplesortstate *) a->p[0]);
		else if (s == 3)
		{
			bool		nl = false;
			Datum		d = 0;

			a->u[1] = tuplesort_getdatum((Tuplesortstate *) a->p[0], true, false, &d, &nl, NULL);
			if (a->u[1] != 0)
			{
				const char *b = VARDATA_ANY(DatumGetPointer(d));

				memcpy(a->p[1], b, sizeof(SiftScopeMapMeasure));
				memcpy(&a->u[2], b + sizeof(SiftScopeMapMeasure), sizeof(uint64));
			}
		}
		else if (s == 4)
			tuplesort_end((Tuplesortstate *) a->p[0]);
	}
	else if (op == 38)
	{
		if (s == 0)
			sift_ixscan_init2((SiftIxScan *) a->p[0], (Relation) a->p[1], (Relation) a->p[2], (Snapshot) a->p[3], (int) a->i[0], (AttrNumber) a->i[1], (AttrNumber) a->i[2]);
		else if (s == 1)
			sift_ixscan_rescan((SiftIxScan *) a->p[0], (ScanKey) a->p[1]);
		else if (s == 2)
		{
			Datum		x = 0;
			Datum		y = 0;
			bool		nx = false;
			bool		ny = false;

			a->u[1] = sift_ixscan_next((SiftIxScan *) a->p[0], &x, &nx, &y, &ny);
			a->u[2] = (uint64) x;
			a->u[3] = (uint64) y;
			a->u[4] = (nx ? 1U : 0U) | (ny ? 2U : 0U);
		}
		else if (s == 3)
			sift_ixscan_end((SiftIxScan *) a->p[0]);
		else if (s == 4)
			sift_scope_key_eq_init((ScanKey) a->p[0], (AttrNumber) a->i[0], (Oid) a->u[1], (Oid) a->u[2], (Datum) a->u[3]);
		else if (s == 5)
		{
			ScanKey		sk = (ScanKey) a->p[0];

			sk->sk_flags = SK_SEARCHARRAY;
			sk->sk_subtype = (Oid) a->u[1];
			a->p[2] = construct_array((Datum *) a->p[1], (int) a->i[0], (Oid) a->u[1], (int) a->i[1], a->u[2] != 0, (char) a->i[2]);
			sk->sk_argument = PointerGetDatum(a->p[2]);
		}
		else if (s == 6)
			a->u[2] = (uint64) sift_scope_key_datum((Oid) a->u[1], (SiftKeyMap *) a->p[0], a->i[0]);
		else if (s == 7)
			a->i[0] = sift_scope_key_code((Oid) a->u[1], (SiftKeyMap *) a->p[0], (Datum) a->u[2]);
		else if (s == 8)
		{
			Relation	ix = (Relation) a->p[0];
			const FormData_pg_index *i = ix->rd_index;

			a->u[4] = ix->rd_rel->relam == BTREE_AM_OID && i->indisvalid && i->indisready &&
				i->indkey.values[0] == (AttrNumber) a->i[0] && ix->rd_indcollation[0] == (Oid) a->u[1] &&
				(!i->indcheckxmin || TransactionIdPrecedes(HeapTupleHeaderGetXmin(ix->rd_indextuple->t_data), TransactionXmin)) &&
				get_opcode(get_opfamily_member(ix->rd_opfamily[0], ix->rd_opcintype[0], ix->rd_opcintype[0], BTEqualStrategyNumber)) == (Oid) a->u[2];
		}
		else if (s == 9)
		{
			List	   *ap = f2s_pred_with_nonnull((Relation) a->p[0], (Relation) a->p[1], (AttrNumber) a->i[0], (AttrNumber) a->i[1]);
			List	   *bp = f2s_pred_with_nonnull((Relation) a->p[0], (Relation) a->p[2], (AttrNumber) a->i[0], (AttrNumber) a->i[1]);

			a->u[1] = predicate_implied_by(ap, bp, false) && predicate_implied_by(bp, ap, false);
			list_free_deep(ap);
			list_free_deep(bp);
		}
		else if (s == 10)
			a->i[1] = sift_ix_att_pos((Relation) a->p[0], (AttrNumber) a->i[0]);
		else if (s == 11)
			((ScanKey) a->p[0])->sk_argument = (Datum) a->u[1];
		else if (s == 12)
			a->u[1] = ((const ScanKeyData *) a->p[0])->sk_func.fn_oid;
	}
	else if (op == 39)
	{
		if (s == 0)
		{
			SiftConnProbe *pr = sift_conn_probe_begin_on(CurrentMemoryContext, (Relation) a->p[0], (Oid) a->u[1], (AttrNumber) a->i[0], (Snapshot) a->p[1]);
			SiftConnProbeScan sc;

			if (a->p[2] != NULL)
				sift_conn_probe_codec(pr, (SiftKeyMap *) a->p[2]);
			sift_conn_pred_begin((SiftConnPred *) a->p[3], (Oid) a->u[2]);
			sift_conn_probe_open(pr, &sc);
			sift_conn_probe_keys(pr, &sc, (const int64 *) a->p[4], (uint32) a->u[3], w5b_journal_row, a->p[5]);
			sift_conn_probe_close(&sc);
			sift_conn_pred_end((SiftConnPred *) a->p[3]);
		}
		else if (s == 1)
			a->u[1] = sift_conn_pred_test((SiftConnPred *) a->p[0], (TupleTableSlot *) a->p[1]);
		else if (s == 2)
		{
			TupleTableSlot *sl = (TupleTableSlot *) a->p[0];
			bool		na = false;
			bool		nb = false;

			a->u[1] = (uint64) slot_getattr(sl, (int) a->i[0], &na);
			a->u[2] = (uint64) slot_getattr(sl, (int) a->i[1], &nb);
			a->u[3] = (na ? 1U : 0U) | (nb ? 2U : 0U);
			a->u[4] = TupleDescAttr(sl->tts_tupleDescriptor, (int) a->i[0] - 1)->atttypid;
			a->u[5] = TupleDescAttr(sl->tts_tupleDescriptor, (int) a->i[1] - 1)->atttypid;
		}
	}
	else if (op == 40)
	{
		if (s == 0)
			*(SiftXlog *) a->p[1] = sift_xlog_start((Relation) a->p[0]);
		else if (s == 1)
		{
			SiftXlog   *x = (SiftXlog *) a->p[0];

			a->p[2] = sift_xlog_register(x, sift_blk_read((Relation) a->p[1], (BlockNumber) a->u[1], SIFT_BUF_LOCK_EXCLUSIVE), 0);
			a->p[3] = BufferGetPage(x->buf[x->n - 1]);
		}
		else if (s == 2)
		{
			const SiftPart *pt = (const SiftPart *) a->p[2];

			sift_page_expect((Relation) a->p[0], (Page) a->p[1], (BlockNumber) a->u[1], (uint16) a->u[2], pt->hdr.part_gen, pt->hdr.part_id);
		}
		else if (s == 3)
			a->u[1] = sift_page_sum_ok((Page) a->p[0]);
		else if (s == 4)
			sift_page_seal((Page) a->p[0]);
		else if (s == 5)
			sift_xlog_done((SiftXlog *) a->p[0]);
		else if (s == 6)
			sift_xlog_catch_release((SiftXlog *) a->p[0], (uint32) a->u[1], InvalidBuffer);
		else if (s == 7)
			a->u[2] = sift_part_page_block((const SiftPart *) a->p[0], (uint32) a->u[1]);
		else if (s == 8)
		{
			a->p[1] = SiftPageGetData((Page) a->p[0]);
			a->u[1] = SiftPageGetUsed((Page) a->p[0]);
		}
		else if (s == 9)
		{
			SiftXlog   *x = (SiftXlog *) a->p[0];
			int			idx = (int) a->i[0];

			a->u[1] = BufferGetBlockNumber(x->buf[idx]);
			a->p[1] = x->page[idx];
			a->p[2] = BufferGetPage(x->buf[idx]);
		}
		else if (s == 10)
		{
#ifdef SIFT_TESTING
			MemoryContext vcx = sift_mem_allocset_create(CurrentMemoryContext, "sift fast_flip crc verify");
			MemoryContext ocx = MemoryContextSwitchTo(vcx);
			uint64		vl = 0;
			void	   *vb = sift_part_read_section((Relation) a->p[0], sift_part_open((Relation) a->p[0], (BlockNumber) a->u[1], a->u[2], 0), SEC_SCOPE_HDR, &vl);

			SIFT_INVARIANT(vb != NULL && vl == a->u[3], "in-place fast_flip: full-section CRC32C verification failed");
			MemoryContextSwitchTo(ocx);
			MemoryContextDelete(vcx);
#endif
		}
	}
}

static void
f2s_op_b_par(uint64 s, F2ScopeArgs *a)
{
	if (s == 0)
		sift_uncommitted_guard_track_part(a->u[2] != 0 ? &((struct SiftDerivedBuild *) a->p[0])->guard : (SiftUncommittedGuard *) a->p[0], (const SiftPartDesc *) a->p[1], a->u[1]);
	else if (s == 1)
	{
		SiftDerivedBase base = {.rel = (Relation) a->p[0], .store = (SiftF2Store *) a->p[1]};

		*(SiftDerivedLinkHeader *) a->p[3] = sift_derived_identity(&base, (Relation) a->p[2]);
	}
	else if (s == 2)
	{
		SiftColMetaPageData m = sift_col_meta_read((Relation) a->p[0]);

		a->u[1] = sift_transform_find_lineage_ref((Relation) a->p[0], &m, (SiftManifestScopeRef *) a->p[1]);
	}
	else if (s == 3)
	{
		ErrorData  *e = sift_run_in_subxact(a->u[1] != 0 ? sift_rs_f2b_preagg_floor_cb : sift_rs_f2b_lin_visit_cb, a->p[0], NULL, NULL, 0);

		if (e != NULL)
			sift_subxact_warn_free(e, a->u[1] != 0
				? "derived index %s failed to report synced version during lineage prune of \"%s\"; holding retention floor"
				: "derived scope index %s failed to report references during cleanup of \"%s\"; retaining bridge and lineage",
				sift_rel_label((Oid) a->u[2]), RelationGetRelationName((Relation) a->p[1]));
		a->u[3] = e != NULL;
	}
	else if (s == 4)
		sift_u64set_init((SiftU64Set *) a->p[0], (uint32) a->u[1]);
	else if (s == 5)
		(void) sift_u64set_add((SiftU64Set *) a->p[0], a->u[1]);
	else if (s == 6)
		sift_u64set_free((SiftU64Set *) a->p[0]);
	else if (s == 8)
	{
		void		(*loop_fn) (int, void *);
		void		(*stop_fn) (void *);

		memcpy(&loop_fn, &a->p[0], sizeof(loop_fn));
		memcpy(&stop_fn, &a->p[1], sizeof(stop_fn));
		PG_TRY();
		{
			sift_par_pool_start((int) a->i[0], loop_fn, stop_fn, a->p[2]);
			loop_fn(0, a->p[2]);
		}
		PG_FINALLY();
		{
			stop_fn(a->p[2]);
			sift_par_pool_drain();
		}
		PG_END_TRY();
	}
	else if (s == 9)
	{
		dsa_pointer dp = dsa_allocate((dsa_area *) a->p[0], (Size) a->u[1]);

		memcpy(dsa_get_address((dsa_area *) a->p[0], dp), a->p[1], (Size) a->u[1]);
		a->u[2] = dp;
	}
	else if (s == 10)
		dsa_free((dsa_area *) a->p[0], (dsa_pointer) a->u[1]);
	else if (s == 11)
	{
		SiftParMember *mem = (SiftParMember *) a->p[0];
		int			sub = (int) a->i[0];

		a->u[1] = 1;
		if (sub == 1)
			sift_par_barrier_await(mem, (int) a->i[1], WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
		else if (sub == 2)
			sift_par_barrier_lead(mem, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
		else if (sub == 3)
			sift_par_barrier_finish(mem);
		else if (sub == 4)
			(ConditionVariableCancelSleep(), sift_par_barrier_leave(mem));
		else if (sub == 5)
			sift_par_barrier_join(mem, (SiftParBarrier *) a->p[1], NULL);
		else if (sub == 6)
			a->u[1] = sift_par_barrier_arrive(mem, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	}
	else if (s == 12)
		a->p[0] = sift_par_enter(false);
	else if (s == 13)
	{
		SiftParLeader *ldr = (SiftParLeader *) a->p[0];

		ldr->snapshot = RegisterSnapshot((Snapshot) a->p[1]);
		a->u[3] = sift_par_setup(ldr, "sift_f2_scope_par_worker", (int) a->i[0], (Size) a->u[1], (Size) a->u[2], ldr->snapshot);
	}
	else if (s == 14)
	{
		SiftParLeader *ldr = (SiftParLeader *) a->p[0];
		bool		ok = sift_par_launch(ldr, (const char *) a->p[1], (Relation) a->p[2], (int) a->i[0], (SiftParMember *) a->p[3]);

		a->u[1] = ok;
		a->i[1] = ok ? ldr->pcxt->nworkers_launched : 0;
	}
	else if (s == 15)
		sift_scope_am_options((Relation) a->p[0], (SiftScopeOptions *) a->p[1]);
}

SiftStatus
sift_f2s_pg_op_b(uint32 op, F2ScopeArgs *a, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;
	uint64		s = a->u[0];

	SIFT_HOST_TRY(err, st)
	{
		if (op <= 5)
			f2s_op_b_cat(op, s, a);
		else if (op <= 20)
			f2s_op_b_storage(op, s, a);
		else if (op == 31)
			f2s_op_b_par(s, a);
		else
			f2s_op_b_exec(op, s, a);
	}
	SIFT_HOST_CATCH();
	return st;
}
