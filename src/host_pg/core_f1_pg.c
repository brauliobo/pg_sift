/*
 * host_pg/core_f1_pg.c - Irreducible PostgreSQL C-API leaf primitives, static
 * vtables, and planner hook glue for Format 1 subsystems backed by Rust
 * (`sift-ffi::r3_f1_ct_ffi`). Every throwing PG call invoked from Rust runs
 * inside `sift_f1_pg_op()` under `SIFT_HOST_TRY` (zero longjmp across Rust).
 */
#include "postgres.h"
#include "storage/lock.h"
#include "storage/proc.h"

#include "access/genam.h"
#include "access/generic_xlog.h"
#include "access/htup_details.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/rmgr.h"
#include "access/table.h"
#include "access/xloginsert.h"
#include "catalog/pg_class.h"
#include "catalog/pg_statistic.h"
#include "catalog/storage.h"
#include "commands/defrem.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "parser/parse_coerce.h"
#include "parser/parsetree.h"
#include "postmaster/autovacuum.h"
#include "storage/procarray.h"
#include "storage/sinval.h"
#include "tcop/pquery.h"
#include "utils/builtins.h"
#include "utils/hsearch.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/portal.h"
#include "utils/syscache.h"

#include "agg/cost/card_est.h"
#include "agg/engine.h"
#include "agg/stats.h"
#include "col/am.h"
#include "col/am/conn_route.h"
#include "col/f1/am.h"
#include "col/f1/build.h"
#include "col/f1/order/bound.h"
#include "col/f1/pagg.h"
#include "col/f1/reader.h"
#include "col/f1/rel_ops.h"
#include "col/f1/scan/int.h"
#undef corrupt
#include "col/f1/seg/int.h"
#include "col/f1/src_exec.h"
#include "col/f1/store_ops.h"
#include "col/f1/store_src.h"
#include "col/f1/wbuf/int.h"
#include "col/pg.h"
#include "col/scope/scope.h"
#include "core/alloc_simd.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/check.h"
#include "core/damage.h"
#include "core/explain.h"
#include "core/f1/dirpart.h"
#undef corrupt
#include "core/f1/freelist/int.h"
#include "core/f1/lane.h"
#include "core/f1/live/live.h"
#include "core/f1/store/int.h"
#include "core/f1/tomb/int.h"
#include "core/horizon.h"
#include "core/limits.h"
#include "core/maint/int.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/ops.h"
#include "core/sql/inspect_ops.h"
#include "core/sql/sql.h"
#include "core/test_guc.h"
#include "core/test_phase.h"
#include "core/visibility/visibility.h"
#include "core/waits.h"
#include "core/wal_conflict.h"
#include "core/worker.h"
#include "host_pg/ffi_pg.h"
#include "table/dispatch.h"
#include "table/f1/cost.h"
#include "table/f1/rel.h"
#include "table/f1/scan_int.h"
#include "table/f1/table.h"
#include "table/f1/vacuum/int.h"
#include "table/fetch_price.h"

#define EDIT_FRAGS 11

typedef struct SiftF1PgArgs
{
	void	   *p[6];
	uint64		u[6];
	int64		i[4];
	uint32		n[4];
	bool		b[4];
} SiftF1PgArgs;

typedef struct HotLink
{
	uint64		succ;
	uint64		pred;
} HotLink;

typedef struct TombSyncBatchScope
{
	MemoryContext bcx;
	SiftMemTracker mt;
} TombSyncBatchScope;

extern int	sift_rs_f1_edit_regions(const uint8 *page, const uint8 *before, size_t headlen, uint16 old_lower, uint16 new_lower, size_t extra_off, size_t extra_len, const uint8 *extra, uint16 (*frag_out)[2]);
extern uint64 sift_rs_f1_dirchain_memo_oldest(void);
extern bool sift_rs_f1_dirchain_memo_evict(void);
extern uint64 sift_rs_f1_dir_memo_oldest(void);
extern bool sift_rs_f1_dir_memo_evict(void);
extern void sift_rs_dirpart_set_cur(SiftDirParts *e);
extern int64 sift_rs_f1_pg_cb(uint32 id, void *p0, void *p1, void *p2, int64 i0, bool b0);
extern double sift_rs_f1_tbl_cost_cb(uint32 id, double a, double b, double c, double d, double e, double f, bool flag);
extern PGDLLEXPORT Datum sift_col_index_choices(PG_FUNCTION_ARGS);
extern const SiftColJournalOps sift_f1_journal_ops;

void		sift_f1_page_edit_begin_raw(SiftPageEdit *e, Buffer buf, char *before, Size headlen);
void		sift_f1_pg_query(uint32 op, SiftF1PgArgs *a);
SiftStatus	sift_f1_pg_op(uint32 op, SiftF1PgArgs *a, SiftErrBuf *err);

#ifdef SIFT_TESTING
int64_t		sift_r3_f1_limit_get(const char *name, int64_t def);

int64_t
sift_r3_f1_limit_get(const char *name, int64_t def)
{
	if (name != NULL)
	{
#define X(id, macro, file, value, unit, what, behaviour, setting, hooked) \
		if (strcmp(name, #id) == 0) \
			return sift_limit_eff[SIFT_LIM_##id];
		SIFT_LIMITS(X)
#undef X
	}
	return def;
}
#endif

static uint64 dc_oldest_cb(void *ctx pg_attribute_unused())
{
	return sift_rs_f1_dirchain_memo_oldest();
}
static bool dc_evict_cb(void *ctx pg_attribute_unused())
{
	return sift_rs_f1_dirchain_memo_evict();
}
static uint64 dm_oldest_cb(void *ctx pg_attribute_unused())
{
	return sift_rs_f1_dir_memo_oldest();
}
static bool dm_evict_cb(void *ctx pg_attribute_unused())
{
	return sift_rs_f1_dir_memo_evict();
}
static const SiftCacheKind dc_cache_kind = {.name = "core_dirchain", .oldest = dc_oldest_cb, .evict_one = dc_evict_cb};
static const SiftCacheKind dm_cache_kind = {.name = "core_dir_memo", .oldest = dm_oldest_cb, .evict_one = dm_evict_cb};

/* ---- Irreducible PG critical-section / generic-WAL page edit primitives ---- */

void
sift_f1_page_edit_begin_raw(SiftPageEdit *e, Buffer buf, char *before, Size headlen)
{
	Page		page = BufferGetPage(buf);

	if (CritSectionCount == 0)
		XLogEnsureRecordSpace(SIFT_EDIT_PAGES - 1, SIFT_EDIT_PAGES * EDIT_FRAGS * 2);
	e->buf = buf;
	e->page = page;
	e->before = before;
	e->headlen = headlen;
	e->lower = ((PageHeader) page)->pd_lower;
	e->extra_len = 0;
	e->special = *SiftPageGetOpaque(page);
	memcpy(before, page, headlen);
#ifdef USE_ASSERTION_CHECKING
	memcpy(e->image, page, BLCKSZ);
#endif
	START_CRIT_SECTION();
}

void
sift_page_edit_begin(SiftPageEdit *e, Buffer buf, Size headlen)
{
	Assert(headlen <= SIFT_EDIT_HEAD);
	sift_f1_page_edit_begin_raw(e, buf, e->head, headlen);
}

void
sift_page_edit_extra(SiftPageEdit *e, Size off, Size len)
{
	SIFT_INVARIANT(len <= sizeof(e->extra) && off <= BLCKSZ - len,
				   "sift: the registered WAL edit region exceeds its size or page bounds");
	e->extra_off = off;
	e->extra_len = len;
	memcpy(e->extra, e->page + off, len);
}

void
sift_page_edit_end(Relation index, SiftPageEdit *e, int n)
{
	uint16		frag[SIFT_EDIT_PAGES][EDIT_FRAGS][2];
	int			nf[SIFT_EDIT_PAGES];
	XLogRecPtr	lsn;

	Assert(n <= SIFT_EDIT_PAGES);
	for (int i = 0; i < n; i++)
	{
		const char *why = !sift_page_layout_ok(e[i].page)
			? "the page is not laid out as a page of the index"
			: (memcmp(&e[i].special, SiftPageGetOpaque(e[i].page), sizeof(e[i].special)) != 0
			   ? "a byte of the special space changed" : NULL);

		if (why)
			ereport(ERROR, (errcode(ERRCODE_INTERNAL_ERROR),
							errmsg("sift index \"%s\": a change of block %u was refused",
								   RelationGetRelationName(index), BufferGetBlockNumber(e[i].buf)),
							errdetail("%s.", why)));	/* check-errors: allow */
		nf[i] = sift_rs_f1_edit_regions((const uint8 *) e[i].page, (const uint8 *) e[i].before,
										e[i].headlen, e[i].lower, ((PageHeader) e[i].page)->pd_lower,
										e[i].extra_off, e[i].extra_len, (const uint8 *) e[i].extra, frag[i]);
#ifdef USE_ASSERTION_CHECKING
		for (int k = 0; k < nf[i]; k++)
			memcpy(e[i].image + frag[i][k][0], (char *) e[i].page + frag[i][k][0], frag[i][k][1]);
		Assert(memcmp(e[i].image, e[i].page, BLCKSZ) == 0);
#endif
		MarkBufferDirty(e[i].buf);
	}
	if (RelationNeedsWAL(index))
	{
		XLogBeginInsert();
		for (int i = 0; i < n; i++)
		{
			XLogRegisterBuffer(i, e[i].buf, REGBUF_STANDARD);
			for (int k = 0; k < nf[i]; k++)
			{
				XLogRegisterBufData(i, (char *) frag[i][k], sizeof(frag[i][k]));
				XLogRegisterBufData(i, (char *) e[i].page + frag[i][k][0], frag[i][k][1]);
			}
		}
		lsn = XLogInsert(RM_GENERIC_ID, 0);
		for (int i = 0; i < n; i++)
			PageSetLSN(e[i].page, lsn);
	}
	for (int i = 0; i < n; i++)
		END_CRIT_SECTION();
}

void
sift_dirpart_mutate(SiftDirParts *e, const SiftDirChange *chg, SiftMetaPageData *meta,
					SiftDirectoryData *dir, Page extra)
{
	sift_rs_dirpart_set_cur(e);
	PG_TRY();
	{
		chg->fn(meta, dir, extra, chg->arg);
	}
	PG_FINALLY();
	{
		sift_rs_dirpart_set_cur(NULL);
	}
	PG_END_TRY();
}

/* ---- Non-throwing flat PG macro/global/inline leaf queries ---- */

void
sift_f1_pg_query(uint32 op, SiftF1PgArgs *a)
{
	if (op == 1)
	{
		Relation	rel = (Relation) a->p[0];

		if (a->p[1] != NULL && a->u[0] > 0)
			strlcpy((char *) a->p[1], RelationGetRelationName(rel), (size_t) a->u[0]);
		a->n[0] = RelationGetRelid(rel);
		a->n[1] = rel->rd_locator.relNumber;
		a->n[2] = rel->rd_locator.spcOid;
		a->n[3] = rel->rd_locator.dbOid;
		a->b[0] = rel->rd_rel->relkind == RELKIND_INDEX;
		a->b[1] = rel->rd_createSubid != InvalidSubTransactionId || rel->rd_firstRelfilelocatorSubid != InvalidSubTransactionId;
		a->b[2] = rel->rd_rel->relkind == RELKIND_PARTITIONED_INDEX;
		a->b[3] = rel->rd_rel->relam == sift_catalog()->am;
		a->i[0] = (rel->rd_index != NULL) ? (int64) rel->rd_index->indrelid : (int64) InvalidOid;
		a->i[1] = (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP ? 1 : 0) |
			(rel->rd_rel->relkind == RELKIND_INDEX && !rel->rd_index->indisready ? 2 : 0);
	}
	else if (op == 2)
	{
		Page		p = BufferGetPage((Buffer) a->i[0]);

		a->p[0] = p;
		a->n[0] = BufferGetBlockNumber((Buffer) a->i[0]);
		a->n[1] = PageIsNew(p) ? 0 : SiftPageGetUsed(p);
		a->b[0] = sift_page_layout_ok(p);
		a->b[1] = PageIsNew(p);
	}
	else if (op == 3)
	{
		a->u[0] = (uint64) work_mem;
		a->i[0] = sift_limit_or(max_segments, a->i[0]);
		a->i[1] = (int64) sift_maintenance_naptime * 1000;
		a->i[2] = (int64) sift_col_unit_rows;
		a->i[3] = (int64) sift_limit(unit_rows, SIFT_COL_UNIT_MAX_ROWS);
		a->n[0] = (uint32) sift_format_version;
		a->n[1] = (uint32) MyProcNumber;
		a->n[2] = SIFT_SB_PAGES;
		a->b[0] = sift_async_maintenance;
		a->b[1] = IsUnderPostmaster && !IsParallelWorker() && !RecoveryInProgress();
		a->b[2] = MyBackendType == B_BG_WORKER;
		a->b[3] = IsParallelWorker();
	}
	else if (op == 4)
	{
		if (a->b[0])
			sift_page_init((Page) a->p[0], (SiftPageType) a->n[0], a->u[0]);
		else
			SiftPageSetUsed((Page) a->p[0], a->n[0]);
	}
	else if (op == 5)
		sift_cache_register(a->n[0] == 0 ? &dc_cache_kind : &dm_cache_kind);
	else if (op == 6)
	{
		Snapshot	s = (Snapshot) a->p[0];

		if (a->b[0])
			s->xmax = (TransactionId) a->n[0];
		else
		{
			a->i[0] = (int64) s->snapshot_type;
			a->n[0] = s->curcid;
		}
	}
	else if (op == 7)
	{
		if (a->n[0] == 0)
			HOLD_INTERRUPTS();
		else if (a->n[0] == 1)
			RESUME_INTERRUPTS();
		else if (a->n[0] == 2)
			pg_read_barrier();
		else if (a->n[0] == 3)
			a->p[0] = CurrentMemoryContext;
		else if (a->n[0] == 4)
			a->p[0] = MemoryContextSwitchTo((MemoryContext) a->p[1]);
		else if (a->n[0] == 5)
		{
			int			elevel = (int) a->i[0];
			ListCell   *lc;

			if (elevel == DEBUG2 && AmAutoVacuumWorkerProcess() && Log_autovacuum_min_duration >= 0)
				elevel = LOG;
			else if (elevel == DEBUG2 && ActivePortal != NULL)
				foreach(lc, ActivePortal->stmts)
				{
					PlannedStmt *ps = lfirst(lc);

					if (IsA(ps, PlannedStmt) && ps->utilityStmt != NULL && IsA(ps->utilityStmt, VacuumStmt))
						foreach_node(DefElem, opt, ((VacuumStmt *) ps->utilityStmt)->options)
							if (strcmp(opt->defname, "verbose") == 0 && defGetBoolean(opt))
								elevel = INFO;
				}
			a->i[0] = elevel;
		}
		else if (a->n[0] == 6)
			SIFT_SPACE_TEST_POINT((int) a->i[0]);
		else if (a->n[0] == 7)
		{
			LOCKTAG		tag;
			Relation	r = (Relation) a->p[0];

			SET_LOCKTAG_RELATION(tag, r->rd_lockInfo.lockRelId.dbId, r->rd_lockInfo.lockRelId.relId);
			a->b[0] = !RecoveryInProgress() && sift_inspect_lock_busy(&tag, ShareUpdateExclusiveLock);
		}
		else if (a->n[0] == 8)
		{
			static const SiftResourceId ph[] = {
				sift_resource_id(col_journal_prune, journal_summary_visits, count),
				sift_resource_id(col_journal_prune, journal_begin_visits, count),
				sift_resource_id(col_journal_prune, journal_pages_visits, count),
				sift_resource_id(col_journal_dir, journal_dir_sync_visits, count),
				sift_resource_id(col_journal_prune, journal_next_visits, count),
				sift_resource_id(col_journal_dir, tomb_journal_dir_append_visits, count),
				sift_resource_id(col_journal_dir, rewrite_dir_push_visits, count),
				sift_resource_id(col_journal_dir, tomb_collect_dir_extents_visits, count),
				sift_resource_id(col_journal_dir, relocate_pjdir_page_visits, count)
			};

			if (a->n[1] < lengthof(ph))
				sift_phase_visit(ph[a->n[1]]);
		}
		else if (a->n[0] == 9)
		{
			HotLink    *l = hash_search((HTAB *) a->p[0], &a->u[0], HASH_FIND, NULL);

			a->b[0] = l != NULL;
			if (l != NULL)
				a->u[1] = l->pred;
		}
		else if (a->n[0] == 10 && a->p[0] != NULL)
		{
			sift_mem_end(&((TombSyncBatchScope *) a->p[0])->mt);
			pfree(a->p[0]);
		}
		else if (a->n[0] == 11)
		{
			((IndexBulkDeleteResult *) a->p[0])->num_index_tuples += a->i[0];
			((IndexBulkDeleteResult *) a->p[0])->tuples_removed += a->i[1];
		}
		else if (a->n[0] == 12)
		{
#ifdef SIFT_TESTING
			a->b[0] = sift_test_col_net;
			a->b[1] = sift_test_space_error;
			a->b[2] = !XLogRecPtrIsInvalid(XactLastRecEnd);
			a->u[0] = XactLastRecEnd;
#else
			a->b[0] = true;
			a->b[1] = false;
#endif
		}
		else if (a->n[0] == 13)
			a->b[0] = in_backoff((const SiftMetaPageData *) a->p[0]);
		else if (a->n[0] == 14)
			a->n[1] = SIFT_RING_SLOT(*(SiftRing *) a->p[0], SIFT_TOMB_MEMO);
		else if (a->n[0] == 15)
		{
			SiftColSegment *seg = (SiftColSegment *) a->p[0];

			a->p[1] = (void *) seg->schema;
			a->p[2] = seg->cut;
			a->n[1] = seg->nsb;
			a->n[2] = (uint32) seg->ncut;
			a->n[3] = (uint32) seg->schema->ncols;
			a->i[0] = seg->hdr ? (int64) seg->hdr->nextents : 0;
		}
		else if (a->n[0] == 16)
			a->n[1] = ((const SiftColSegment *) a->p[0])->sbdir[a->n[2]].nrows;
		else if (a->n[0] == 17)
		{
			const SiftColDef *col = &((const SiftColSchema *) a->p[0])->cols[a->n[1]];

			a->n[2] = col->store;
			a->i[0] = sift_crun_key(col, a->i[1]);
		}
		else if (a->n[0] == 18)
		{
			const SiftColRel *rel = (const SiftColRel *) a->p[0];

			a->p[1] = rel->f1->cut;
			a->p[2] = rel->schema->cols;
			a->i[0] = rel->f1->ncut;
			a->i[1] = sizeof(SiftColDef);
		}
		else if (a->n[0] == 19)
			a->p[1] = ((SiftTblRel *) a->p[0])->dir;
		else if (a->n[0] == 20)
			a->b[0] = sift_col_is_index((Relation) a->p[0]) && sift_col_key_cut(sift_col_rel((Relation) a->p[0]));
		else if (a->n[0] == 21)
		{
			a->b[0] = sift_pjdir_is_v2((Page) a->p[0]);
			a->b[1] = a->b[0] ? sift_pjdir_crc_ok((Page) a->p[0]) : true;
			a->n[1] = sift_pjdir_cap(a->b[0]);
		}
		else if (a->n[0] == 22)
			sift_pjdir_seal((Page) a->p[0]);
		else if (a->n[0] == 23)
		{
			a->n[1] = sift_pjdir_init_bytes(a->b[0]);
			a->n[2] = sift_pjdir_cap(a->b[0]);
		}
		else if (a->n[0] == 24)
			a->u[0] = sizeof(SiftPageEdit);
		else if (a->n[0] == 25)
			a->b[0] = sift_srun_active((const SiftSortRunSet *) a->p[0]);
		else if (a->n[0] == 26)
			sift_stat_add((SiftStat) a->n[1], a->i[0]);
		else if (a->n[0] == 27)
			a->b[0] = sift_tbl_seg_unfrozen((const SiftSegEntry *) a->p[0]);
	}
}


/* ---- Thin PG planner hooks & static vtables ---- */

static set_rel_pathlist_hook_type f1_prev_pathlist_hook;

static void
f1_tbl_vector_price(PlannerInfo *root, const RelOptInfo *rel, double *bu, double *fu)
{
	const Oid	relid = planner_rt_fetch(rel->relid, root)->relid;
	Bitmapset  *used = NULL;
	AttrNumber	last;

	*bu = *fu = 0.0;
	pull_varattnos((Node *) rel->reltarget->exprs, rel->relid, &used);
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		pull_varattnos((Node *) ri->clause, rel->relid, &used);
	last = bms_is_member(-FirstLowInvalidHeapAttributeNumber, used)
		? rel->max_attr : Max(0, bms_prev_member(used, -1) + FirstLowInvalidHeapAttributeNumber);
	for (AttrNumber a = 1; a <= last; a++)
	{
		HeapTuple	tp = SearchSysCache2(ATTNUM, ObjectIdGetDatum(relid), Int16GetDatum(a));

		if (!HeapTupleIsValid(tp))
			continue;
		if (!((Form_pg_attribute) GETSTRUCT(tp))->attisdropped)
		{
			Form_pg_attribute att = (Form_pg_attribute) GETSTRUCT(tp);
			double		d = 0.0;
			uint8		k = att->attlen > 0 ? 0 : (TypeCategory(att->atttypid) == TYPCATEGORY_STRING ? 1 : 2);

			if (k == 1)
			{
				HeapTuple	stp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(relid), Int16GetDatum(a), BoolGetDatum(false));

				d = sift_rs_f1_tbl_cost_cb(0, HeapTupleIsValid(stp) ? ((Form_pg_statistic) GETSTRUCT(stp))->stadistinct : 0.0, rel->tuples, 0, 0, 0, 0, HeapTupleIsValid(stp));
				if (HeapTupleIsValid(stp))
					ReleaseSysCache(stp);
			}
			*bu = sift_rs_f1_tbl_cost_cb(1, k, d, *bu, *fu, 0, 0, false);
			*fu = sift_rs_f1_tbl_cost_cb(2, k, d, *bu, *fu, 0, 0, false);
		}
		ReleaseSysCache(tp);
	}
}

static Cost
f1_tbl_scan_price(PlannerInfo *root, const IndexPath *path, double rows, double corr)
{
	const RelOptInfo *rel = path->indexinfo->rel;
	double		bu = 0.0;
	double		fu = 0.0;

	if (path->path.pathtype != T_IndexOnlyScan)
		f1_tbl_vector_price(root, rel, &bu, &fu);
	return sift_rs_f1_tbl_cost_cb(3, rel->allvisfrac, rel->tuples, rows, corr, bu, fu, path->path.pathtype == T_IndexOnlyScan);
}

static Cost
f1_tbl_bm_price(PlannerInfo *root, const IndexPath *path, double rows, double corr pg_attribute_unused())
{
	const RelOptInfo *rel = path->indexinfo->rel;
	double		bu = 0.0;
	double		fu = 0.0;

	f1_tbl_vector_price(root, rel, &bu, &fu);
	return sift_rs_f1_tbl_cost_cb(4, rel->tuples, rows, bu, 0, 0, 0, false);
}

#define F1_COST_FN(fn, pr) static void fn(PlannerInfo *r, IndexPath *p, double l, Cost *s, Cost *t, Selectivity *sel, double *c, double *pg) { sift_tbl_priced_index_cost(r, p, l, s, t, sel, c, pg, (pr)); }
F1_COST_FN(f1_tbl_icost, f1_tbl_scan_price)
F1_COST_FN(f1_tbl_bcost, f1_tbl_bm_price)

static void
f1_tbl_price_reads(PlannerInfo *root pg_attribute_unused(), Oid relid, RelOptInfo *rel)
{
	List	   *halves = NIL;

	if (!sift_tbl_is_f1_oid(relid))
		return;
	foreach_node(IndexOptInfo, index, rel->indexlist)
	{
		if (index->amhasgettuple && index->amhasgetbitmap)
		{
			IndexOptInfo *half = makeNode(IndexOptInfo);

			memcpy(half, index, sizeof(IndexOptInfo));
			half->amhasgettuple = false;
			half->amcostestimate = f1_tbl_bcost;
			index->amhasgetbitmap = false;
			halves = lappend(halves, half);
		}
		index->amcostestimate = index->amhasgettuple ? f1_tbl_icost : f1_tbl_bcost;
	}
	rel->indexlist = list_concat(rel->indexlist, halves);
}

static Path *
f1_tbl_seq_scan(PlannerInfo *root, RelOptInfo *rel, Relids outer, int workers)
{
	Path	   *path = create_seqscan_path(root, rel, outer, workers);

	path->total_cost += sift_rs_f1_tbl_cost_cb(5, rel->tuples, path->rows, rel->rows, 0, 0, 0, false);
	return path;
}

static void
f1_set_rel_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (rte->rtekind == RTE_RELATION && !rte->inh && rte->tablesample == NULL && !IS_DUMMY_REL(rel) && sift_tbl_is_f1_oid(rte->relid))
	{
		Relids		outer = rel->lateral_relids;
		int			workers = compute_parallel_worker(rel, rel->pages, -1, max_parallel_workers_per_gather);

		rel->pathlist = rel->partial_pathlist = NIL;
#if PG_VERSION_NUM >= 180000
		if (!create_tidscan_paths(root, rel))
#endif
		{
			add_path(rel, f1_tbl_seq_scan(root, rel, outer, 0));
			if (rel->consider_parallel && outer == NULL && workers > 0)
				add_partial_path(rel, f1_tbl_seq_scan(root, rel, NULL, workers));
			create_index_paths(root, rel);
#if PG_VERSION_NUM < 180000
			create_tidscan_paths(root, rel);
#endif
		}
	}
	if (f1_prev_pathlist_hook)
		f1_prev_pathlist_hook(root, rel, rti, rte);
}

SIFT_REL_INFO_HOOK(f1_cost, f1_tbl_price_reads)

void
sift_tbl_f1_cost_init(void)
{
	f1_cost_install();
	f1_prev_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = f1_set_rel_pathlist;
}

Jsonb *
sift_f1_json_member(Datum doc, const char *key)
{
	Jsonb	   *jb = DatumGetJsonbP(doc);
	JsonbValue	jv;

	if (!JB_ROOT_IS_OBJECT(jb) || getKeyJsonValueFromContainer(&jb->root, key, strlen(key), &jv) == NULL)
		return NULL;
	return JsonbValueToJsonb(&jv);
}

const SiftF1JsonType sift_f1_json_types[SIFT_F1_NJSON_TYPES] = {
	{SIFT_SRC_JT_STRING, "string"}, {SIFT_SRC_JT_NUMBER, "number"}, {SIFT_SRC_JT_BOOLEAN, "boolean"},
	{SIFT_SRC_JT_OBJECT, "object"}, {SIFT_SRC_JT_ARRAY, "array"}, {SIFT_SRC_JT_NONE, NULL}, {SIFT_SRC_JT_NULL, "null"}
};

static void f1_delta_open(SiftDeltaReader *r, const void *b)
{
	sift_phase_visit(sift_resource_id(col_delta_snapshot, reader_open_visits, count));
	((SiftF1Src *) r->source)->src = sift_f1_open_reader(r->source, b);
}
static const void *f1_delta_next(SiftDeltaReader *r)
{
	SiftF1Src  *s = r->source;

	sift_phase_visit(sift_resource_id(col_delta_snapshot, reader_next_visits, count));
	return s->rd->next(s->src, &s->unit) ? &s->unit : NULL;
}
static const void *f1_delta_changes(const void *source, uint32 unit)
{
	const SiftF1Src *s = source;
	/* check-memory: allow bounded to one F1 unit */
	uint64	   *bits = MemoryContextAllocZero(s->unit_cx, SIFT_COL_NWORDS(s->unit.nrow) * sizeof(uint64));

	sift_phase_visit(sift_resource_id(col_delta_snapshot, reader_changes_visits, count));
	Assert(unit == s->unit.sb);
	s->rd->live(s->src, &s->unit, bits);
	return bits;
}
static void f1_delta_close(SiftDeltaReader *r)
{
	((SiftF1Src *) r->source)->rd->close(((SiftF1Src *) r->source)->src);
}
const SiftDeltaOps sift_f1_delta_ops = {f1_delta_open, f1_delta_next, f1_delta_changes, f1_delta_close, NULL};

#define F1_INSP_V(fn, id) static void fn(const SiftApiRel *r, SiftApiSpace *s) { sift_rs_f1_pg_cb((id), (void *) r, s, NULL, 0, false); }
#define F1_INSP_P(fn, id) static void fn(PartRow *row, Relation rel) { sift_rs_f1_pg_cb((id), row, rel, NULL, 0, false); }
#define F1_INSP_M(fn, id) static void fn(const SiftApiRel *r, MaintainResult *res, bool f) { sift_rs_f1_pg_cb((id), (void *) r, res, NULL, 0, f); }
F1_INSP_V(insp_sd, 4)
F1_INSP_V(insp_st, 5)
F1_INSP_P(insp_pc, 6)
F1_INSP_P(insp_pt, 7)
F1_INSP_M(insp_md, 9)
F1_INSP_M(insp_mt, 10)
static void insp_fl(StatusRow *row, const SiftApiRel *r, const SiftApiSpace *sp)
{
	sift_rs_f1_pg_cb(8, row, (void *) r, (void *) sp, 0, false);
}
static int64 insp_pr(Relation idx, bool p)
{
	return sift_rs_f1_pg_cb(11, idx, NULL, NULL, 0, p);
}
static void insp_qm(Relation rel, bool al, int c pg_attribute_unused(), const char *rsn pg_attribute_unused())
{
	sift_rs_f1_pg_cb(12, rel, NULL, NULL, 0, al);
}
static bool insp_lw(Relation rel)
{
	return sift_rs_f1_pg_cb(13, rel, NULL, NULL, 0, false) != 0;
}

const SiftInspectOps sift_directory_inspect_ops = {
	.space = insp_sd, .parts = insp_pc, .status = insp_fl, .maintain = insp_md,
	.progress_total = insp_pr, .quarantine_mark = insp_qm, .quarantine_flags = sift_store_meta_flags, .long_words = insp_lw,
	.format_note = {[SIFT_API_COL] = "Format 1.x (fully supported; optional REINDEX INDEX CONCURRENTLY upgrades to Format 2.0)"}
};
const SiftInspectOps sift_f1_table_inspect_ops = {
	.space = insp_st, .parts = insp_pt, .status = insp_fl, .maintain = insp_mt, .progress_total = insp_pr,
	.format_note = {[SIFT_API_TABLE] = "Format 1.x (fully supported; optional SELECT * FROM sift.upgrade_table(...) upgrades to Format 2.0)"}
};

static Datum
f1_sql(SiftColSqlFn fn, FunctionCallInfo fcinfo)
{
	static Datum (*const tab[]) (PG_FUNCTION_ARGS) = {
		[SIFT_SQL_SPACE] = sift_col_f1_space, [SIFT_SQL_EXTENTS] = sift_col_f1_extents,
		[SIFT_SQL_SHRINK_HISTORY] = sift_col_f1_shrink_history, [SIFT_SQL_INDEX_INFO] = sift_col_f1_index_info,
		[SIFT_SQL_SEGMENTS] = sift_col_f1_segments, [SIFT_SQL_LEAVES] = sift_col_f1_leaves,
		[SIFT_SQL_SECTIONS] = sift_col_f1_sections, [SIFT_SQL_VERIFY] = sift_col_f1_verify,
		[SIFT_SQL_MAINTAIN] = sift_col_f1_maintain, [SIFT_SQL_MAINTENANCE_DUE] = sift_col_f1_maintenance_due,
		[SIFT_SQL_MAINTENANCE_STATUS] = sift_col_f1_maintenance_status, [SIFT_SQL_TRACKING] = sift_col_f1_tracking,
		[SIFT_SQL_WORKER_STATE] = sift_worker_state_dir, [SIFT_SQL_WORKER_HISTORY] = sift_worker_history_dir,
		[SIFT_SQL_REFRESH] = sift_col_f1_refresh, [SIFT_SQL_CLUSTERING] = sift_col_f1_clustering,
		[SIFT_SQL_CHOICES] = sift_col_index_choices
	};

	return tab[fn](fcinfo);
}

const SiftColFormatOps sift_col_f1_ops = {
	.major = 1, .name = "f1", .first_build_phase = PG_INT64_MIN,
	.max_leaves = sift_f1_max_leaves, .init_rel = sift_f1_init_rel, .stored_layout = sift_f1_stored_layout,
	.rekey_layout = sift_f1_rekey_layout, .alter_check = sift_f1_alter_check, .derived_leaves = sift_f1_derived_leaves,
	.check_build_features = sift_f1_check_build_features, .ambuild = sift_col_ambuild, .ambuildempty = sift_col_ambuildempty,
	.ambuildphasename = sift_col_ambuildphasename, .aminsert = sift_col_aminsert, .ambulkdelete = sift_col_ambulkdelete,
	.amvacuumcleanup = sift_col_amvacuumcleanup, .amcostestimate = sift_col_amcostestimate, .ambeginscan = sift_col_ambeginscan,
	.amrescan = sift_col_amrescan, .amgetbitmap = sift_col_amgetbitmap, .amgettuple = sift_col_amgettuple,
	.amendscan = sift_col_amendscan, .amcanreturn = sift_col_amcanreturn, .ammarkpos = sift_col_ammarkpos,
	.amrestrpos = sift_col_amrestrpos, .flush_held = sift_col_f1_flush_held, .track_trigger = sift_col_f1_track_old_rows,
	.track_reconcile = sift_col_f1_track_reconcile, .tracks_addresses = false, .sql = f1_sql,
	.journal = &sift_f1_journal_ops, .check = sift_col_f1_check
};

const SiftTableFormatOps sift_tbl_f1_ops = {
	.format_major = 1, .name = "f1", .tam = &sift_tbl_f1_methods, .stages_rows = true,
	.option_names = sift_tbl_f1_option_names, .option_default = sift_tbl_f1_option_default,
	.filter_page = sift_tbl_filter_page, .paths_check = sift_tbl_f1_paths_check,
	.nvblocks = sift_tbl_nvblocks, .row_ends = sift_tbl_f1_chain_end, .check = sift_tbl_f1_check
};

StaticAssertDecl(offsetof(SiftTblScan, ops) == offsetof(SiftTblScanHeader, ops), "a scan starts with SiftTblScanHeader");
