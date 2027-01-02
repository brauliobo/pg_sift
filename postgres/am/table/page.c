#include "postgres.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "access/genam.h"
#include "access/generic_xlog.h"
#include "access/htup_details.h"
#include "access/multixact.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/rmgr.h"
#include "access/table.h"
#include "access/xloginsert.h"
#include "catalog/pg_class.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_trigger.h"
#include "catalog/storage.h"
#include "commands/defrem.h"
#include "commands/vacuum.h"
#include "datatype/timestamp.h"
#include "nodes/makefuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "parser/parse_coerce.h"
#include "parser/parsetree.h"
#include "pgstat.h"
#include "postmaster/autovacuum.h"
#include "rewrite/rewriteHandler.h"
#include "storage/procarray.h"
#include "storage/sinval.h"
#include "tcop/pquery.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/hsearch.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/portal.h"
#include "utils/syscache.h"
#include "utils/tuplesort.h"
#include "agg/engine.h"
#include "agg/ffi.h"
#include "col/ffi.h"
#include "col/f1/ffi.h"
#include "col/f1/portable.h"
#include "core/f1/lane.h"
#include "access/amapi.h"
#include "access/detoast.h"
#include "access/heapam.h"
#include "access/xact.h"
#include "access/xlog_internal.h"
#include "catalog/index.h"
#include "catalog/namespace.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_inherits.h"
#include "commands/event_trigger.h"
#include "commands/tablecmds.h"
#include "commands/trigger.h"
#include "executor/spi.h"
#include "funcapi.h"
#include "pgstat.h"
#include "replication/decode.h"
#include "replication/slot.h"
#include "replication/snapbuild.h"
#include "storage/dsm.h"
#include "storage/lmgr.h"
#include "storage/shm_toc.h"
#include "tcop/utility.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/guc.h"
#include "utils/inval.h"
#include "utils/regproc.h"
#include "col/pg.h"
#include "core/runtime.h"
#include "core/sift.h"
#include "core/scan_types.h"
#include "core/ffi.h"
#include "postgres/ffi.h"
#include "table/f1/ffi.h"
#include "nodes/pg_list.h"
#undef corrupt
#include "col/f1/portable.h"
#include "core/cachebudget.h"
#include "core/f1/lane.h"
#undef corrupt
#include "core/limits.h"
#include "core/maint/ffi.h"
#include "postgres/callbacks/am.h"
static inline int64 sift_crun_key(const SiftColDef *def, int64 key) { return (def->store == SIFT_COLS_F4 || def->store == SIFT_COLS_F8) && key == -1 ? 0 : key; }
static inline bool sift_tbl_seg_unfrozen(const SiftSegEntry *e) {
	return e->kind == SIFT_SEG_IMMUTABLE && ((e->flags & SIFT_SEG_VERS) || (e->format < SIFT_COL_FORMAT_VERS && e->reserved != 0));
}
#define EDIT_FRAGS 11
extern int sift_rs_f1_edit_regions(const uint8 *page, const uint8 *before, size_t headlen, uint16 old_lower, uint16 new_lower, size_t extra_off, size_t extra_len, const uint8 *extra, uint16 (*frag_out)[2]);
extern uint64 sift_rs_f1_dirchain_memo_oldest(void);
extern bool sift_rs_f1_dirchain_memo_evict(void);
extern uint64 sift_rs_f1_dir_memo_oldest(void);
extern bool sift_rs_f1_dir_memo_evict(void);
#define sift_rs_dirpart_set_cur ((void (*)(SiftDirParts *e)) sift_vtbl_f1_host[33])
extern int64 sift_rs_f1_pg_cb(uint32 id, void *p0, void *p1, void *p2, int64 i0, bool b0);
extern double sift_rs_f1_tbl_cost_cb(uint32 id, double a, double b, double c, double d, double e, double f, bool flag);
extern PGDLLEXPORT Datum sift_col_index_choices(PG_FUNCTION_ARGS);
extern const SiftColJournalOps sift_f1_journal_ops;
void		sift_f1_page_edit_begin_raw(SiftPageEdit *e, Buffer buf, char *before, Size headlen);
#ifdef SIFT_TESTING
int64_t		sift_r3_f1_limit_get(const char *name, int64_t def);
int64_t sift_r3_f1_limit_get(const char *name, int64_t def) {
	if (name != NULL) {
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
static bool dc_evict_cb(void *ctx pg_attribute_unused()) { return sift_rs_f1_dirchain_memo_evict(); }
static uint64 dm_oldest_cb(void *ctx pg_attribute_unused())
{
	return sift_rs_f1_dir_memo_oldest();
}
static bool dm_evict_cb(void *ctx pg_attribute_unused()) { return sift_rs_f1_dir_memo_evict(); }
static const SiftCacheKind dc_cache_kind = {.name = "core_dirchain", .oldest = dc_oldest_cb, .evict_one = dc_evict_cb};
static const SiftCacheKind dm_cache_kind = {.name = "core_dir_memo", .oldest = dm_oldest_cb, .evict_one = dm_evict_cb};
void sift_f1_page_edit_begin_raw(SiftPageEdit *e, Buffer buf, char *before, Size headlen) {
	Page		page = BufferGetPage(buf);
	if (CritSectionCount == 0)
		XLogEnsureRecordSpace(SIFT_EDIT_PAGES - 1, SIFT_EDIT_PAGES * EDIT_FRAGS * 2);
	e->buf = buf;
	e->page = page;
	e->before = before;
	e->headlen = headlen;
	e->lower = ((PageHeader) page)->pd_lower;
	e->extra_off = 0;
	e->extra_len = 0;
	e->special = *SiftPageGetOpaque(page);
	memcpy(before, page, headlen);
	START_CRIT_SECTION();
}
void sift_page_edit_begin(SiftPageEdit *e, Buffer buf, Size headlen) {
	Assert(headlen <= SIFT_EDIT_HEAD);
	sift_f1_page_edit_begin_raw(e, buf, e->head, headlen);
}
void sift_page_edit_extra(SiftPageEdit *e, Size off, Size len) {
	SIFT_INVARIANT(len <= sizeof(e->extra) && off <= BLCKSZ - len,
				   "sift: the registered WAL edit region exceeds its size or page bounds");
	e->extra_off = off;
	e->extra_len = len;
	memcpy(e->extra, e->page + off, len);
}
void sift_page_edit_end(Relation index, SiftPageEdit *e, int n)
{
	uint16		frag[SIFT_EDIT_PAGES][EDIT_FRAGS][2];
	int			nf[SIFT_EDIT_PAGES];
	XLogRecPtr	lsn;
	Assert(n <= SIFT_EDIT_PAGES);
	for (int i = 0; i < n; i++) {
		const char *why = !sift_page_layout_ok(e[i].page)
			? "the page is not laid out as a page of the index"
			: (memcmp(&e[i].special, SiftPageGetOpaque(e[i].page), sizeof(e[i].special)) != 0
			   ? "a byte of the special space changed" : NULL);
		if (why)
			ereport(ERROR, (errcode(ERRCODE_INTERNAL_ERROR),
							errmsg("sift index \"%s\": a change of block %u was refused", RelationGetRelationName(index), BufferGetBlockNumber(e[i].buf)),
							errdetail("%s.", why)));	/* check-errors: allow */
		nf[i] = sift_rs_f1_edit_regions((const uint8 *) e[i].page, (const uint8 *) e[i].before,
										e[i].headlen, e[i].lower, ((PageHeader) e[i].page)->pd_lower,
										e[i].extra_off, e[i].extra_len, (const uint8 *) e[i].extra, frag[i]);
		MarkBufferDirty(e[i].buf);
	}
	if (RelationNeedsWAL(index)) {
		XLogBeginInsert();
		for (int i = 0; i < n; i++) {
			XLogRegisterBuffer(i, e[i].buf, REGBUF_STANDARD);
			for (int k = 0; k < nf[i]; k++) {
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
void sift_dirpart_mutate(SiftDirParts *e, const SiftDirChange *chg, SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra) {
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
SIFT_PG_ACCESSOR(sift_inspect_pg_relation, (void *arg_p0, void *arg_p1, uint64 arg_u0, uint32 *arg_n0, uint32 *arg_n1, uint32 *arg_n2, uint32 *arg_n3, bool *arg_b0, bool *arg_b1, bool *arg_b2, bool *arg_b3, int64 *arg_i0, int64 *arg_i1))
{
	Relation	rel = (Relation) arg_p0;
	if (arg_p1 != NULL && arg_u0 > 0)
		strlcpy((char *) arg_p1, RelationGetRelationName(rel), (size_t) arg_u0);
	(*arg_n0) = RelationGetRelid(rel);
	(*arg_n1) = rel->rd_locator.relNumber;
	(*arg_n2) = rel->rd_locator.spcOid;
	(*arg_n3) = rel->rd_locator.dbOid;
	(*arg_b0) = rel->rd_rel->relkind == RELKIND_INDEX;
	(*arg_b1) = rel->rd_createSubid != InvalidSubTransactionId || rel->rd_firstRelfilelocatorSubid != InvalidSubTransactionId;
	(*arg_b2) = rel->rd_rel->relkind == RELKIND_PARTITIONED_INDEX;
	(*arg_b3) = rel->rd_rel->relam == sift_catalog()->am;
	(*arg_i0) = (rel->rd_index != NULL) ? (int64) rel->rd_index->indrelid : (int64) InvalidOid;
	(*arg_i1) = (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP ? 1 : 0) |
		(rel->rd_rel->relkind == RELKIND_INDEX && !rel->rd_index->indisready ? 2 : 0);
}
SIFT_PG_ACCESSOR(sift_inspect_pg_page, (int64 arg_i0, void **arg_p0, uint32 *arg_n0, uint32 *arg_n1, bool *arg_b0, bool *arg_b1))
{
	Page		p = BufferGetPage((Buffer) arg_i0);
	(*arg_p0) = p;
	(*arg_n0) = BufferGetBlockNumber((Buffer) arg_i0);
	(*arg_n1) = PageIsNew(p) ? 0 : SiftPageGetUsed(p);
	(*arg_b0) = sift_page_layout_ok(p);
	(*arg_b1) = PageIsNew(p);
}
SIFT_PG_ACCESSOR(sift_inspect_pg_limits, (uint64 *arg_u0, int64 *arg_i0, int64 *arg_i1, int64 *arg_i2, int64 *arg_i3, uint32 *arg_n0, uint32 *arg_n1, uint32 *arg_n2, bool *arg_b0, bool *arg_b1, bool *arg_b2, bool *arg_b3))
{
	(*arg_u0) = (uint64) work_mem;
	(*arg_i0) = sift_limit_or(max_segments, (*arg_i0));
	(*arg_i1) = (int64) sift_maintenance_naptime * 1000;
	(*arg_i2) = (int64) sift_col_unit_rows;
	(*arg_i3) = (int64) sift_limit(unit_rows, SIFT_COL_UNIT_MAX_ROWS);
	(*arg_n0) = (uint32) sift_format_version;
	(*arg_n1) = (uint32) MyProcNumber;
	(*arg_n2) = SIFT_SB_PAGES;
	(*arg_b0) = sift_async_maintenance;
	(*arg_b1) = IsUnderPostmaster && !IsParallelWorker() && !RecoveryInProgress();
	(*arg_b2) = MyBackendType == B_BG_WORKER;
	(*arg_b3) = IsParallelWorker();
}
SIFT_PG_ACCESSOR(sift_inspect_pg_cache, (uint32 arg_n0))
{
	sift_cache_register(arg_n0 == 0 ? &dc_cache_kind : &dm_cache_kind);
}
#ifdef SIFT_TESTING
static const SiftResourceId journal_phases[] = {
	[0] = sift_resource_id(col_journal_prune, journal_summary_visits, count),
	[1] = sift_resource_id(col_journal_prune, journal_begin_visits, count),
	[2] = sift_resource_id(col_journal_prune, journal_pages_visits, count),
	[3] = sift_resource_id(col_journal_dir, journal_dir_sync_visits, count),
	[4] = sift_resource_id(col_journal_prune, journal_next_visits, count),
	[5] = sift_resource_id(col_journal_dir, tomb_journal_dir_append_visits, count),
	[6] = sift_resource_id(col_journal_dir, rewrite_dir_push_visits, count),
	[7] = sift_resource_id(col_journal_dir, tomb_collect_dir_extents_visits, count),
	[8] = sift_resource_id(col_journal_dir, relocate_pjdir_page_visits, count)
};
#endif
SIFT_PG_ACCESSOR(sift_inspect_pg_runtime,
				 (uint32 arg_n0, void **arg_p0, void **arg_p1, int64 *arg_i0, bool *arg_b0, uint32 *arg_n1,
				  uint64 *arg_u0, uint64 *arg_u1, int64 *arg_i1, bool *arg_b1, bool *arg_b2, void **arg_p2,
				  uint32 *arg_n2, uint32 *arg_n3))
{
	if (arg_n0 == 0)
		HOLD_INTERRUPTS();
	else if (arg_n0 == 1)
		RESUME_INTERRUPTS();
	else if (arg_n0 == 2)
		pg_read_barrier();
	else if (arg_n0 == 3)
		(*arg_p0) = CurrentMemoryContext;
	else if (arg_n0 == 4)
		(*arg_p0) = MemoryContextSwitchTo((MemoryContext) (*arg_p1));
	else if (arg_n0 == 5) {
		int			elevel = (int) (*arg_i0);
		ListCell   *lc;
		if (elevel == DEBUG2 && AmAutoVacuumWorkerProcess() && Log_autovacuum_min_duration >= 0)
			elevel = LOG;
		else if (elevel == DEBUG2 && ActivePortal != NULL)
			foreach(lc, ActivePortal->stmts) {
				PlannedStmt *ps = lfirst(lc);
				if (IsA(ps, PlannedStmt) && ps->utilityStmt != NULL && IsA(ps->utilityStmt, VacuumStmt))
					foreach_node(DefElem, opt, ((VacuumStmt *) ps->utilityStmt)->options)
						if (strcmp(opt->defname, "verbose") == 0 && defGetBoolean(opt))
							elevel = INFO;
			}
		(*arg_i0) = elevel;
	} else if (arg_n0 == 6)
		SIFT_SPACE_TEST_POINT((int) (*arg_i0));
	else if (arg_n0 == 7) {
		LOCKTAG		tag;
		Relation	r = (Relation) (*arg_p0);
		SET_LOCKTAG_RELATION(tag, r->rd_lockInfo.lockRelId.dbId, r->rd_lockInfo.lockRelId.relId);
		(*arg_b0) = !RecoveryInProgress() && sift_inspect_lock_busy(&tag, ShareUpdateExclusiveLock);
	} else if (arg_n0 == 8) {
#ifdef SIFT_TESTING
		if ((*arg_n1) < lengthof(journal_phases))
			sift_phase_visit(journal_phases[(*arg_n1)]);
#endif
	} else if (arg_n0 == 9) {
		HotLink    *l = hash_search((HTAB *) (*arg_p0), &(*arg_u0), HASH_FIND, NULL);
		(*arg_b0) = l != NULL;
		if (l != NULL)
			(*arg_u1) = l->pred;
	} else if (arg_n0 == 10) {
		sift_mem_delete_release((MemoryContext) (*arg_p0));
	} else if (arg_n0 == 11) {
		((IndexBulkDeleteResult *) (*arg_p0))->num_index_tuples += (*arg_i0);
		((IndexBulkDeleteResult *) (*arg_p0))->tuples_removed += (*arg_i1);
	} else if (arg_n0 == 12) {
#ifdef SIFT_TESTING
		(*arg_b0) = sift_test_col_net;
		(*arg_b1) = sift_test_space_error;
		(*arg_b2) = !XLogRecPtrIsInvalid(XactLastRecEnd);
		(*arg_u0) = XactLastRecEnd;
#else
		(*arg_b0) = true;
		(*arg_b1) = false;
#endif
	} else if (arg_n0 == 13)
		(*arg_b0) = in_backoff((const SiftMetaPageData *) (*arg_p0));
	else if (arg_n0 == 15) {
		SiftColSegment *seg = (SiftColSegment *) (*arg_p0);
		(*arg_p1) = (void *) seg->schema;
		(*arg_p2) = seg->cut;
		(*arg_n1) = seg->nsb;
		(*arg_n2) = (uint32) seg->ncut;
		(*arg_n3) = (uint32) seg->schema->ncols;
		(*arg_i0) = seg->hdr ? (int64) seg->hdr->nextents : 0;
	} else if (arg_n0 == 16)
		(*arg_n1) = ((const SiftColSegment *) (*arg_p0))->sbdir[(*arg_n2)].nrows;
	else if (arg_n0 == 17) {
		const SiftColDef *col = &((const SiftColSchema *) (*arg_p0))->cols[(*arg_n1)];
		(*arg_n2) = col->store;
		(*arg_i0) = sift_crun_key(col, (*arg_i1));
	} else if (arg_n0 == 18) {
		const SiftColRel *rel = (const SiftColRel *) (*arg_p0);
		(*arg_p1) = rel->f1->cut;
		(*arg_p2) = rel->schema->cols;
		(*arg_i0) = rel->f1->ncut;
		(*arg_i1) = sizeof(SiftColDef);
	} else if (arg_n0 == 19)
		(*arg_p1) = ((SiftTblRel *) (*arg_p0))->dir;
	else if (arg_n0 == 20)
		(*arg_b0) = sift_col_is_index((Relation) (*arg_p0)) && sift_col_key_cut(sift_col_rel((Relation) (*arg_p0)));
	else if (arg_n0 == 26)
		sift_stat_add((SiftStat) (*arg_n1), (*arg_i0));
	else if (arg_n0 == 27)
		(*arg_b0) = sift_tbl_seg_unfrozen((const SiftSegEntry *) (*arg_p0));
}
static set_rel_pathlist_hook_type f1_prev_pathlist_hook;
static void f1_tbl_vector_price(PlannerInfo *root, const RelOptInfo *rel, double *bu, double *fu)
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
	for (AttrNumber a = 1; a <= last; a++) {
		HeapTuple	tp = SearchSysCache2(ATTNUM, ObjectIdGetDatum(relid), Int16GetDatum(a));
		if (!HeapTupleIsValid(tp))
			continue;
		if (!((Form_pg_attribute) GETSTRUCT(tp))->attisdropped) {
			Form_pg_attribute att = (Form_pg_attribute) GETSTRUCT(tp);
			double		d = 0.0;
			uint8		k = att->attlen > 0 ? 0 : (TypeCategory(att->atttypid) == TYPCATEGORY_STRING ? 1 : 2);
			if (k == 1) {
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
static Cost f1_tbl_scan_price(PlannerInfo *root, const IndexPath *path, double rows, double corr) {
	const RelOptInfo *rel = path->indexinfo->rel;
	double		bu = 0.0;
	double		fu = 0.0;
	if (path->path.pathtype != T_IndexOnlyScan)
		f1_tbl_vector_price(root, rel, &bu, &fu);
	return sift_rs_f1_tbl_cost_cb(3, rel->allvisfrac, rel->tuples, rows, corr, bu, fu, path->path.pathtype == T_IndexOnlyScan);
}
static Cost f1_tbl_bm_price(PlannerInfo *root, const IndexPath *path, double rows, double corr pg_attribute_unused()) {
	const RelOptInfo *rel = path->indexinfo->rel;
	double		bu = 0.0;
	double		fu = 0.0;
	f1_tbl_vector_price(root, rel, &bu, &fu);
	return sift_rs_f1_tbl_cost_cb(4, rel->tuples, rows, bu, 0, 0, 0, false);
}
#define F1_COST_FN(fn, pr) static void fn(PlannerInfo *r, IndexPath *p, double l, Cost *s, Cost *t, Selectivity *sel, double *c, double *pg) { sift_tbl_priced_index_cost(r, p, l, s, t, sel, c, pg, (pr)); }
F1_COST_FN(f1_tbl_icost, f1_tbl_scan_price)
F1_COST_FN(f1_tbl_bcost, f1_tbl_bm_price)
static void f1_tbl_price_reads(PlannerInfo *root pg_attribute_unused(), Oid relid, RelOptInfo *rel) {
	List	   *halves = NIL;
	if (!sift_tbl_is_f1_oid(relid))
		return;
	foreach_node(IndexOptInfo, index, rel->indexlist) {
		if (index->amhasgettuple && index->amhasgetbitmap) {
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
static Path * f1_tbl_seq_scan(PlannerInfo *root, RelOptInfo *rel, Relids outer, int workers) {
	Path	   *path = create_seqscan_path(root, rel, outer, workers);
	path->total_cost += sift_rs_f1_tbl_cost_cb(5, rel->tuples, path->rows, rel->rows, 0, 0, 0, false);
	return path;
}
static void f1_set_rel_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (rte->rtekind == RTE_RELATION && !rte->inh && rte->tablesample == NULL && !IS_DUMMY_REL(rel) && sift_tbl_is_f1_oid(rte->relid)) {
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
void sift_tbl_f1_cost_init(void) {
	f1_cost_install();
	f1_prev_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = f1_set_rel_pathlist;
}
Jsonb * sift_f1_json_member(Datum doc, const char *key) {
	Jsonb	   *jb = DatumGetJsonbP(doc);
	JsonbValue	jv;
	if (!JB_ROOT_IS_OBJECT(jb) || getKeyJsonValueFromContainer(&jb->root, key, strlen(key), &jv) == NULL)
		return NULL;
	return JsonbValueToJsonb(&jv);
}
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
	uint64	   *bits = MemoryContextAllocZero(s->unit_cx, mul_size((Size) SIFT_COL_NWORDS(s->unit.nrow), sizeof(uint64)));
	sift_phase_visit(sift_resource_id(col_delta_snapshot, reader_changes_visits, count));
	Assert(unit == s->unit.sb);
	s->rd->live(s->src, &s->unit, bits);
	return bits;
}
static void f1_delta_close(SiftDeltaReader *r) { ((SiftF1Src *) r->source)->rd->close(((SiftF1Src *) r->source)->src); }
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
Datum f1_sql(SiftColSqlFn fn, FunctionCallInfo fcinfo)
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
StaticAssertDecl(offsetof(SiftTblScan, ops) == offsetof(SiftTblScanHeader, ops), "a scan starts with SiftTblScanHeader");
SiftStatus sift_table_pg_drop_bases(Relation in_relation, List *in_list, bool in_bool, List **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*out_value = sift_derived_drop_bases(in_relation, in_list,
		                                     in_bool != 0 && (in_relation)->rd_rel->relpersistence !=
		                                                         RELPERSISTENCE_TEMP);
	); }
SiftStatus sift_table_pg_request_base(Relation in_relation, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_request_for_base_part(in_relation, SIFT_BASE_COMPRESSED | SIFT_BASE_REBUILT, 0)); }
SiftStatus sift_table_pg_wants_restart(Relation in_relation, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = ((in_relation)->rd_index->indisvalid && sift_derived_wants_restart(in_relation))); }
SiftStatus sift_table_pg_request_refresh(Relation in_relation, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_request(in_relation)); }
SiftStatus sift_table_pg_refresh_index(Relation in_relation, Relation in_relation2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if ((in_relation)->rd_index->indisvalid && sift_am_oid_is_derived((in_relation)->rd_rel->relam))
			sift_derived_refresh_now(in_relation2, in_relation);
	); }
SiftStatus sift_table_pg_alter_options(Relation in_relation, Relation in_relation2, uint64 in_amount, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_derived_alter_options(in_relation, in_relation2, (in_amount & 1) != 0, (in_amount & 2) != 0));
}
SiftStatus sift_table_pg_localize_base(Relation in_relation, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_localize_base(in_relation)); }
SiftStatus sift_table_pg_set_options(Node *in_node, Relation in_relation, List *in_list, Oid in_oid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		check_stack_depth();
		EventTriggerAlterTableStart(in_node);
		EventTriggerAlterTableRelid(in_oid);
		sift_derived_set_options(in_relation, in_list);
		foreach_node(AlterTableCmd, c, in_list)
		    EventTriggerCollectAlterTableSubcmd((Node *)c, InvalidObjectAddress);
		EventTriggerAlterTableEnd();
		*out_value = ((in_relation)->rd_rel->relkind == RELKIND_PARTITIONED_INDEX);
	); }
SiftStatus sift_table_pg_sync_parent(Relation in_relation, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_sync_parent_depend(in_relation)); }
SiftStatus sift_table_pg_renamed_base(Relation in_relation, Oid in_oid, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_renamed_base(in_relation, in_oid)); }
SiftStatus sift_table_pg_sync_partitions(Oid in_oid, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_sync_index_partitions(in_oid)); }
SiftStatus sift_table_pg_partition_ddl(Node *node, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_partition_ddl(node)); }
SiftStatus sift_table_pg_check_lookup_type(const char *in_str, Oid in_oid, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_list_lookup_check_type(in_oid, in_str)); }
SiftStatus sift_table_pg_validate_compression(const char *in_str, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_col_validate_compression(in_str)); }
SiftStatus sift_table_pg_maintenance_option(DefElem *defelem, bool *out_ok, char **out_name, char **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		DefElem *o = defelem;
		*out_name = o->defname;
		*out_value = o->arg ? defGetString(o) : NULL;
		*out_ok = sift_maintenance_option(o->defname);
	); }
SiftStatus sift_table_pg_copy_alter(AlterTableStmt *altertablestmt, List *in_list, AlterTableStmt **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AlterTableStmt *as = makeNode(AlterTableStmt);
		*as = *castNode(AlterTableStmt, altertablestmt);
		as->cmds = in_list;
		*out_value = as;
	); }
void sift_table_pg_event_trigger(FunctionCallInfo in_fc, bool *out_ok, Node **out_tree, const char **out_event) {
	EventTriggerData *ev = CALLED_AS_EVENT_TRIGGER(in_fc) ? (EventTriggerData *)(in_fc)->context : NULL;
	*out_tree = ev ? ev->parsetree : NULL;
	*out_event = ev ? (void *)ev->event : NULL;
	*out_ok = ev != NULL;
}
SiftStatus sift_table_pg_alter_lock(AlterTableStmt *altertablestmt, LOCKMODE *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = AlterTableGetLockLevel((altertablestmt)->cmds)); }
SiftStatus sift_table_pg_option_check(const SiftTableFormatOps *in_ops, Relation in_relation, const char *in_str, const char *in_str2, const char **in_char, bool *out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out_value = (in_ops)->option_check_set(in_relation, in_str, in_str2, in_char));
}
SiftStatus sift_table_pg_option_known(const SiftTableFormatOps *in_ops, const char *in_str, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = (in_ops)->option_known(in_str)); }
SiftStatus sift_table_pg_option_default(const SiftTableFormatOps *in_ops, const char *in_str, const char **in_char, const char **out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out_value = (in_ops)->option_default(in_str, in_char));
}
SiftStatus sift_table_pg_paths_changed(const SiftTableFormatOps *in_ops, Relation in_relation, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if ((in_ops)->paths_changed)
			(in_ops)->paths_changed(in_relation);
	); }
SiftStatus sift_table_pg_dropping(const SiftTableFormatOps *in_ops, Oid in_oid, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if ((in_ops)->dropping)
			(in_ops)->dropping(in_oid);
	); }
SiftStatus sift_table_pg_check(const SiftTableFormatOps *in_ops, SiftCheck *in_check, Relation in_relation, SiftErrBuf *err) { SIFT_LEAF_TRY((in_ops)->check(in_check, in_relation)); }
SiftStatus sift_table_pg_ddl_before(const SiftTableFormatOps *in_ops, Relation in_relation, Node *node, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if ((in_ops)->ddl_before)
			(in_ops)->ddl_before(in_relation, castNode(AlterTableStmt, node));
	); }
SiftStatus sift_table_pg_ddl_after(const SiftTableFormatOps *in_ops, Relation in_relation, Node *node, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if ((in_ops)->ddl_after)
			(in_ops)->ddl_after(in_relation, node);
	); }
void sift_table_pg_option_flags(const SiftTableFormatOps *in_ops, uint32 *out_value) { *out_value = ((in_ops)->option_known != NULL) | ((uint64)((in_ops)->option_check_set != NULL) << 1); }
SiftStatus sift_table_pg_require_acl(Oid in_oid, AclMode in_mask, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_require_acl(in_oid, in_mask)); }
SiftStatus sift_table_pg_require_writable(const char *in_str, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_require_writable(in_str)); }
SiftStatus sift_table_pg_require_table(Relation in_relation, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tbl_require(in_relation)); }
SiftStatus sift_table_pg_check_publication(Relation in_relation, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tbl_check_publication(in_relation)); }
SiftStatus sift_table_pg_acl_error(const char *in_str, Oid in_oid, char in_kind, AclResult aclresult, SiftErrBuf *err) {
	SIFT_LEAF_TRY(aclcheck_error(aclresult, get_relkind_objtype(in_kind), in_str ? in_str : sift_rel_name(in_oid)));
}
extern void sift_store_invalidate(Oid oid);
SiftStatus sift_table_pg_invalidate_class(Oid in_oid, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_store_invalidate(in_oid)); }
SiftStatus sift_table_pg_config_scan(Relation in_relation, Oid in_oid, bool in_bool, SysScanDesc *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation cfg = in_relation;
		List *ix = RelationGetIndexList(cfg);
		Oid idx = ix != NIL ? linitial_oid(ix) : InvalidOid;
		ScanKeyData k;
		list_free(ix);
		SIFT_INVARIANT(in_bool != 0 || OidIsValid(idx), "sift.table_option_values has no index");
		ScanKeyInit(&k, 1, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(in_oid));
		*out_value = systable_beginscan(cfg, idx, OidIsValid(idx), NULL, 1, &k);
	); }
SiftStatus sift_table_pg_config_next(Relation in_relation, SysScanDesc sysscandesc, HeapTuple *out_tuple, char **out_name, char **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		HeapTuple tup = systable_getnext(sysscandesc);
		TupleDesc d = RelationGetDescr(in_relation);
		*out_tuple = tup;
		if (HeapTupleIsValid(tup)) {
			bool nl;
			*out_name = TextDatumGetCString(heap_getattr(tup, 2, d, &nl));
			*out_value = TextDatumGetCString(heap_getattr(tup, 3, d, &nl));
		}
	); }
SiftStatus sift_table_pg_delete_tuple(Relation in_relation, HeapTuple in_tuple, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_cat_delete(in_relation, &(in_tuple)->t_self)); }
SiftStatus sift_table_pg_insert_option(Relation in_relation, const char *in_str, const char *in_str2, Oid in_oid, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum v[3] = {ObjectIdGetDatum(in_oid), CStringGetTextDatum(in_str), CStringGetTextDatum(in_str2)};
		bool nl[3] = {false, false, false};
		sift_cat_insert(in_relation, heap_form_tuple(RelationGetDescr(in_relation), v, nl));
	); }
SiftStatus sift_table_pg_slot_attrs(TupleTableSlot *in_slot, int *out_natts, Datum **out_values, bool **out_nulls, TupleDesc *out_desc, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TupleTableSlot *sl = in_slot;
		slot_getallattrs(sl);
		*out_values = sl->tts_values;
		*out_nulls = sl->tts_isnull;
		*out_desc = sl->tts_tupleDescriptor;
		*out_natts = sl->tts_tupleDescriptor->natts;
	); }
SiftStatus sift_table_pg_minimal_tuple(Relation in_relation, TupleTableSlot *in_slot, Datum *in_values, bool *out_ok, MinimalTuple *out_tuple, SiftErrBuf *err) { SIFT_LEAF_TRY(
		bool sf = false;
		TupleTableSlot *sl = in_slot;
		if (in_values != NULL) {
			TupleDesc d = RelationGetDescr(in_relation);
			TupleTableSlot *ex = MakeSingleTupleTableSlot(d, &TTSOpsVirtual);
			memcpy(ex->tts_values, in_values, d->natts * sizeof(Datum));
			memcpy(ex->tts_isnull, sl->tts_isnull, d->natts * sizeof(bool));
			ExecStoreVirtualTuple(ex);
			*out_tuple = ExecFetchSlotMinimalTuple(ex, &sf);
			ExecDropSingleTupleTableSlot(ex);
		} else
			*out_tuple = ExecFetchSlotMinimalTuple(sl, &sf);
		*out_ok = sf;
	); }
SiftStatus sift_table_pg_parse_integer(const char *in_str, int in_number, bool *out_ok, int *out_value, const char **out_hint, SiftErrBuf *err) { SIFT_LEAF_TRY(
		int x = 0;
		const char *hm = NULL;
		int fl = in_number == 1 ? GUC_UNIT_KB : in_number == 2 ? GUC_UNIT_MB : 0;
		bool ok = parse_int(in_str, &x, fl, &hm);
		*out_value = x;
		*out_hint = (void *)hm;
		*out_ok = ok;
	); }
SiftStatus sift_table_pg_text_datum(const char *in_str, Datum *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = CStringGetTextDatum(in_str)); }
SiftStatus sift_table_pg_primary_key(Relation in_relation, AttrNumber *out_attnum, int *out_natts, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation rel = in_relation;
		list_free(RelationGetIndexList(rel));
		*out_attnum = 0;
		if (OidIsValid(rel->rd_pkindex)) {
			Relation idx = index_open(rel->rd_pkindex, AccessShareLock);
			*out_attnum = idx->rd_index->indkey.values[0];
			index_close(idx, AccessShareLock);
		}
		*out_natts = RelationGetDescr(rel)->natts;
	); }
SiftStatus sift_table_pg_option_names(FunctionCallInfo in_fc, Relation in_relation, Datum **out_names, int *out_count, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum *ns;
		int n;
		InitMaterializedSRF(in_fc, 0);
		deconstruct_array_builtin(DatumGetArrayTypeP(sift_tbl_ops(in_relation)->option_names()), TEXTOID, &ns,
		                          NULL, &n);
		*out_names = ns;
		*out_count = n;
	); }
SiftStatus sift_table_pg_option_name(Datum *in_values, int in_number, Datum *out_datum, char **out_name, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum d = (in_values)[in_number];
		*out_name = TextDatumGetCString(d);
		*out_datum = d;
	); }
SiftStatus sift_table_pg_option_text(const char *in_str, text **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = cstring_to_text(in_str)); }
SiftStatus sift_table_pg_fill_tuple(TupleDesc in_descriptor, Datum *in_values, bool *in_nulls, HeapTupleHeader heaptupleheader, uint8 in_flags, Size in_size, bool in_bool, SiftErrBuf *err) {
	SIFT_LEAF_TRY(HeapTupleHeader th = heaptupleheader; TupleDesc d = in_descriptor; HeapTupleHeaderSetNatts(th, d->natts); th->t_hoff = in_flags;
		heap_fill_tuple(d, in_values, in_nulls, (char *)th + in_flags, in_size, &th->t_infomask, in_bool != 0 ? th->t_bits : NULL););
}
SiftStatus sift_table_pg_paths_scan(Relation in_relation, Snapshot in_snapshot, Oid in_oid, SysScanDesc *out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(ScanKeyData key; ScanKeyInit(&key, 1, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(in_oid));
		*out_value = systable_beginscan(in_relation, InvalidOid, false, in_snapshot, 1, &key););
}
SiftStatus sift_table_pg_paths_next(Relation in_relation, SysScanDesc sysscandesc, bool *out_ok, HeapTuple *out_tuple, char **out_name, char **out_path, SiftErrBuf *err) {
	SIFT_LEAF_TRY(HeapTuple tup = systable_getnext(sysscandesc); TupleDesc d = RelationGetDescr(in_relation); *out_tuple = tup;
		if (HeapTupleIsValid(tup)) { bool nl; *out_name = NameStr(*DatumGetName(heap_getattr(tup, 2, d, &nl))); *out_path = TextDatumGetCString(heap_getattr(tup, 3, d, &nl)); }
		*out_ok = HeapTupleIsValid(tup););
}
SiftStatus sift_table_pg_paths_args(FunctionCallInfo in_fc, Oid *out_relid, char **out_column, char **out_path, SiftErrBuf *err) {
	SIFT_LEAF_TRY(FunctionCallInfo fcinfo = in_fc; SIFT_ARG_REQUIRED(0, "sift.table_paths_check", "tbl"); SIFT_ARG_REQUIRED(1, "sift.table_paths_check", "col");
		*out_column = NameStr(*PG_GETARG_NAME(1)); *out_path = PG_ARGISNULL(2) ? NULL : text_to_cstring(PG_GETARG_TEXT_PP(2)); *out_relid = PG_GETARG_OID(0););
}
SiftStatus sift_table_pg_paths_check(Relation in_relation, const char *in_str, AttrNumber attrnumber, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tbl_ops(in_relation)->paths_check(in_relation, attrnumber, in_str)); }
SiftStatus sift_table_pg_hot_attrs(Relation rel, bool *out_ok, Bitmapset **out_attrs, SiftErrBuf *err) {
	SIFT_LEAF_TRY(Bitmapset *attrs = RelationGetIndexAttrBitmap(rel, INDEX_ATTR_BITMAP_HOT_BLOCKING); *out_attrs = attrs;
		*out_ok = !bms_is_empty(attrs) && bms_is_empty(RelationGetIndexAttrBitmap(rel, INDEX_ATTR_BITMAP_SUMMARIZED)););
}
SiftStatus sift_table_pg_tuple_stats(Relation r, Oid oid, double *out_dead, double *out_tuples, SiftErrBuf *err) {
	SIFT_LEAF_TRY(PgStat_StatTabEntry *tab = pgstat_fetch_stat_tabentry(oid);
		*out_dead = tab ? Max((double)tab->dead_tuples, 0.0) : 0.0; *out_tuples = r->rd_rel->reltuples;);
}
SiftStatus sift_table_pg_attr_equal(Relation in_relation, HeapTuple in_tuple, MinimalTuple minimaltuple, AttrNumber attrnumber, bool *out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(TupleDesc desc = RelationGetDescr(in_relation); MinimalTuple mt = minimaltuple;
		HeapTupleData nw = {.t_len = mt->t_len + MINIMAL_TUPLE_OFFSET, .t_data = (HeapTupleHeader)((char *)mt - MINIMAL_TUPLE_OFFSET)};
		bool on, nn; Form_pg_attribute att = TupleDescAttr(desc, attrnumber - 1);
		Datum ov = heap_getattr(in_tuple, attrnumber, desc, &on), fv = heap_getattr(&nw, attrnumber, desc, &nn);
		*out_value = on == nn && (on || datumIsEqual(ov, fv, att->attbyval, att->attlen)););
}
SiftStatus sift_table_pg_serializable(bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = IsolationIsSerializable()); }
SiftStatus sift_table_pg_virtual_minimal(TupleTableSlot *in_slot, uint32 in_number, MinimalTuple *out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
#if PG_VERSION_NUM >= 180000
		*out_value = TTSOpsVirtual.copy_minimal_tuple(in_slot, in_number);
#else
		*out_value = TTSOpsVirtual.copy_minimal_tuple(in_slot);
#endif
	);
}
SiftStatus sift_table_pg_relation_get(Oid in_oid, Relation *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_relation_get(in_oid)); }
SiftStatus sift_table_pg_column_expr(Relation in_relation, int in_number, Var **out_variable, Expr **out_expression, SiftErrBuf *err) {
	SIFT_LEAF_TRY(Relation rel = in_relation; Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), in_number - 1);
		*out_variable = att->attisdropped ? NULL : makeVar(1, (AttrNumber)in_number, att->atttypid, att->atttypmod, att->attcollation, 0);
		*out_expression = att->attgenerated == ATTRIBUTE_GENERATED_STORED ? expression_planner((Expr *)build_column_default(rel, att->attnum)) : NULL;);
}
SiftStatus sift_table_pg_wide_type(Oid t, bool *out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out_value = t == NUMERICOID || t == INTERVALOID || t == UUIDOID || t == BYTEAOID || t == INETOID || t == CIDROID || t == MACADDROID || t == MACADDR8OID || t == TIMETZOID || t == BITOID || t == VARBITOID || type_is_array(t) || type_is_range(t) || type_is_multirange(t););
}
SiftStatus sift_table_pg_finite_key(Datum in_datum, int in_number, bool *out_ok, int64 *out_key, SiftErrBuf *err) {
	SIFT_LEAF_TRY(Numeric nm = DatumGetNumeric(in_datum);
		if (numeric_is_nan(nm) || numeric_is_inf(nm)) { *out_ok = 0; }
		else { *out_key = (uint64)sift_col_numeric_key(in_number, in_datum, SIFT_COL_ROUND_NEAREST); *out_ok = 1; });
}
SiftStatus sift_table_pg_bitmap_next(TableScanDesc in_scan, OffsetNumber *offsetnumber, bool *out_ok, BlockNumber *out_block, bool *out_lossy, bool *out_recheck, int *out_count, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
#if PG_VERSION_NUM >= 180000
		TBMIterateResult r;
		if (!tbm_iterate(&in_scan->st.rs_tbmiterator, &r)) { *out_ok = 0; }
		else { CHECK_FOR_INTERRUPTS(); *out_block = r.blockno; *out_lossy = r.lossy; *out_recheck = r.recheck;
			*out_count = r.lossy ? -1 : tbm_extract_page_tuple(&r, offsetnumber, MaxHeapTuplesPerPage); *out_ok = 1; }
#else
		*out_ok = 0;
#endif
	);
}
typedef void (*TableLinkFn)(Page, Page, Page, void *);
SiftStatus sift_table_pg_lane_grow(Relation r, TableLinkFn fn, void *arg, BlockNumber blk, uint64 gen, int lane, Buffer cur, Buffer *out_buf, bool *out_cr, SiftErrBuf *err) {
	SIFT_LEAF_TRY(bool cr = false; *out_buf = sift_lane_grow(r, gen, blk, lane, cur, TBL_PAGE_INIT, PG_UINT32_MAX, fn, arg, &cr); *out_cr = cr;);
}
SiftStatus sift_table_pg_lane_tail(Relation r, BlockNumber blk, uint64 gen, Buffer *out_buf, int *out_lane, SiftErrBuf *err) {
	SIFT_LEAF_TRY(BlockNumber tail = blk; int lane = 0; *out_buf = sift_lane_lock_tail(r, gen, &tail, 1, &lane); *out_lane = lane;);
}
SiftStatus sift_table_pg_read_locked(Relation r, BlockNumber blk, int mode, Buffer *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_lane_read_locked(r, blk, mode)); }
SiftStatus sift_table_pg_tomb_edit(const SiftTombAppend *a, const SiftTomb *t, SiftPageEdit *e, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tomb_edit(a, t, e)); }
SiftStatus sift_table_pg_tomb_init(SiftTombLog *t, MemoryContext p, SiftDirSnapshot **d, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tomb_init(t, p, d)); }
SiftStatus sift_table_pg_tomb_segment(Relation r, SiftSegEntry *e, uint8 f, SiftSegKind k, SiftErrBuf *err) { SIFT_LEAF_TRY(*e = sift_tomb_new_segment(r, k, f)); }
SiftStatus sift_table_pg_tomb_prepare(Relation r, SiftTombLog *l, SiftTombAppend *a, const SiftTomb *t, SiftErrBuf *err) { SIFT_LEAF_TRY(*a = sift_tomb_prepare_update(r, l, t)); }
SiftStatus sift_table_pg_tomb_release(Relation r, const SiftTombAppend *a, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tomb_release_update(r, a)); }
SiftStatus sift_table_pg_maint_replace(Relation r, SiftWriteTarget *wt, const uint64 *o, const SiftSegEntry *e, SiftExtent *x, const char *s, int n, TimestampTz ts, uint64 d, int n2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_maint_replace(r, wt, o, n2, e, x, n, s, ts, d));
}
SiftStatus sift_table_pg_request_worker(Relation r, SiftWorkerKind k, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_maint_request_worker(r, k)); }
SiftStatus sift_table_pg_worker_connect(ErrorContextCallback *c, Datum d, Oid *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_maint_worker_connect(d, c)); }
SiftStatus sift_table_pg_free_stats(Relation r, SiftFreeStats *fs, SiftErrBuf *err) { SIFT_LEAF_TRY(*fs = sift_store_free_stats(r)); }
SiftStatus sift_table_pg_init_meta(SiftWriteTarget *wt, const SiftOptions *o, const char *s, uint32 n, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_store_init_meta(wt, o, n, s)); }
SiftStatus sift_table_pg_net_refresh(Relation r, SiftTblRel *t, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tbl_net_refresh(r, t)); }
SiftStatus sift_table_pg_parallel_enter(bool c, SiftParLeader **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_par_enter(c != 0)); }
SiftStatus sift_table_pg_parallel_setup(SiftParLeader *l, const char *s, Size a, Size b, int n, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_par_setup(l, s, n, a, b, NULL)); }
SiftStatus sift_table_pg_parallel_launch(SiftParLeader *l, const char *s, Relation r, int n, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_par_launch(l, s, r, n, NULL)); }
SiftStatus sift_table_pg_launch_workers(SiftParLeader *l, int *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_par_launch_workers(l)); }
SiftStatus sift_table_pg_parallel_wait(SiftParLeader *l, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_par_wait(l)); }
SiftStatus sift_table_pg_parallel_end(SiftParLeader *l, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_par_end(l)); }
SiftStatus sift_table_pg_worker_begin(SiftParWorker *w, shm_toc *t, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_par_worker_begin(w, t)); }
SiftStatus sift_table_pg_worker_end(SiftParWorker *w, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_par_worker_end(w)); }
void sift_table_pg_err_segment(SiftErrCtx *c, uint64 g) { sift_errctx_segment(c, g); }
SiftStatus sift_table_pg_lane_extents(Relation r, const SiftSegEntry *e, SiftExtent **out, int *n, SiftErrBuf *err) { SIFT_LEAF_TRY(int c = 0; *out = sift_lane_extents(r, e, &c); *n = c;); }
SiftStatus sift_table_pg_tomb_rewrite(Relation r, SiftTombLog *l, SiftTombKeep k, void *a, SiftErrBuf *err) { SIFT_LEAF_TRY((void)sift_tomb_rewrite(r, l, k, a)); }
SiftStatus sift_table_pg_recycle(Relation r, bool b, uint64 a, int n, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void)sift_recycle(r); (void)sift_maint_orphan_sweep(r); if (b) sift_maint_space_budget(r, n, a););
}
SiftStatus sift_table_pg_schema_create(MemoryContext p, const SiftColDef *d, int n, SiftColSchema **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_cschema_create(p, d, n)); }
SiftStatus sift_table_pg_segment_dirty(SiftColSegment *s, uint32 n, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_cseg_dirty(s, n)); }
void sift_table_pg_unit_sb(SiftColSegment *s, uint32 n, uint32 *out) { *out = sift_cseg_unit_sb(s, n); }
SiftStatus sift_table_pg_shred_create(MemoryContext p, TupleDesc d, const char *s, int n, SiftColShredAdapter **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_col_shred_create_for(p, d, n, s)); }
SiftStatus sift_table_pg_zone_preds(SiftSrcZoneTests *z, MemoryContext p, const int *i, const SiftSrcConst *c, const SiftSrcPrune *pr, SiftColPred *cp, int n, int *out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out = sift_srczone_preds(z, p, i, c, pr, n, cp));
}
SiftStatus sift_table_pg_shred_row(SiftColShredAdapter *a, const Datum *d, const bool *b, SiftColRow *r, const int *i, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_col_shred_row(a, d, b, r, i, CurrentMemoryContext)); }
SiftStatus sift_table_pg_vacuum_delay(SiftErrBuf *err) { SIFT_LEAF_TRY(sift_vacuum_delay_point()); }
SiftStatus sift_table_pg_update_relstats(Relation r, BlockNumber b, double c, TransactionId x, MultiXactId m, bool fl, SiftErrBuf *err) {
	SIFT_LEAF_TRY(bool fz = false, mz = false; sift_vac_update_relstats(r, b, c, 0, 0, fl != 0, x, m, &fz, &mz, false););
}
SiftStatus sift_table_pg_report_vacuum(Relation r, double c, double c2, TimestampTz ts, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_pgstat_report_vacuum(r, c, c2, ts)); }
SiftStatus sift_table_pg_maintenance_lock(Relation r, bool b, TransactionId x, bool *ok, uint64 *hor, SiftErrBuf *err) {
	SIFT_LEAF_TRY(FullTransactionId h = FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), x); *hor = U64FromFullTransactionId(h); *ok = sift_maint_lock(r, b != 0););
}
SiftStatus sift_table_pg_snapshot_conflict(Relation r, uint64 a, SiftErrBuf *err) {
	SIFT_LEAF_TRY(FullTransactionId h = FullTransactionIdFromU64(a); FullTransactionIdRetreat(&h); (void)sift_wal_snapshot_conflict(r, InvalidBlockNumber, h););
}
SiftStatus sift_table_pg_worker_nap(int n, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_worker_nap(n)); }
SiftStatus sift_table_pg_flush_reads(Relation r, SiftMetaPageData *m, SiftMetaReads *mr, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_scans_note(r, m); sift_reads_flush(r, NULL, NULL, mr);); }
SiftStatus sift_table_pg_count_scan(Relation r, SiftErrBuf *err) { SIFT_LEAF_TRY(pgstat_count_heap_scan(r)); }
SiftStatus sift_table_pg_vacuum_deferred(uint64 a, int n, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_vacuum_say_deferred(n, a)); }
SiftStatus sift_table_pg_tomb_entries(Relation r, const SiftDirSnapshot *d, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_tomb_entries(r, d)); }
SiftStatus sift_table_pg_dir_copy(const SiftDirSnapshot *s, SiftDirSnapshot **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_dir_copy(s)); }
SiftStatus sift_table_pg_dir_update(Relation r, const SiftDirChange *c, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_dir_update(r, c)); }
SiftStatus sift_table_pg_phase_wait(int n, SiftErrBuf *err) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
	sift_test_phase_wait_id((SiftTestPhase)n);
#endif
); }
SiftStatus sift_table_pg_test_gate(int n, SiftErrBuf *err) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
	sift_tbl_gate(n);
#endif
); }
SiftStatus sift_table_pg_missing_relation(Oid oid, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_rel_missing(oid)); }
void sift_table_pg_maint_unlock(Relation r) { sift_maint_unlock(r); }
SiftStatus sift_table_pg_check_inspect(Oid oid, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_check_inspect(oid)); }
SiftStatus sift_table_pg_batch_add(SiftColBatch *b, const SiftColRow *r, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_cbatch_add(b, r)); }
SiftStatus sift_table_pg_batch_version(SiftColBatch *b, const SiftColRow *r, TransactionId x, CommandId c, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_cbatch_add_ver(b, r, x, c)); }
SiftStatus sift_table_pg_batch_create(MemoryContext p, const SiftColSchema *s, SiftColBatch **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_cbatch_create(p, s)); }
SIFT_PG_LEAF(sift_root_pg_column, (int32 arg_i320, void **arg_p1, int32 *arg_i322, void **arg_p0, void **arg_p2, int32 arg_i323, int32 arg_i324, uint32 *arg_u320, uint64 *arg_u640, uint64 *arg_u641, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0 || k == 1) {
		SiftColRel *rel = (*arg_p1);
		if (k == 0) { rel->f1 = palloc0(sizeof(SiftColF1Rel)); (*arg_i322) = sift_conn_leaves((*arg_p0), (*arg_p2), arg_i323, arg_i324, rel->f1->conn_found, &rel->f1->nconn); }
		else { rel->f1->policy = palloc_array(SiftCcPolicy, rel->schema->ncols); sift_col_parse_compression((*arg_p0), (*arg_p2), rel->schema->ncols, rel->f1->policy); }
	} else if (k == 3) { const char *p = (*arg_p0); (*arg_p1) = sift_ident_take(&p, ","); (*arg_p0) = (void *) p; }
	else if (k == 4 || k == 5) (k == 4 ? (sift_col_alter_reconcile((*arg_p0)), sift_list_lookup_format1((*arg_p0))) : sift_conn_route_check_parents((*arg_p0), (*arg_p1), SIFT_FORMAT_MAJOR));
	else if (k == 6) {
		SiftColIndexMeta *m = palloc(sizeof(SiftColIndexMeta)); *m = *sift_col_index_defs((*arg_p0));
		m->cols = sift_col_rel_private((*arg_p0), CurrentMemoryContext)->meta.cols; (*arg_p1) = m; (*arg_p2) = &m->stats; (*arg_u320) = m->heapoid;
	} else if (k == 7) {
		SiftColIndexStats *ms = (*arg_p2); BlockNumber rp = RelationGetNumberOfBlocks((*arg_p0)), vis = 0, cln = 0;
		ms->heap_pages = rp; sift_vis_count((*arg_p0), rp, &vis, &cln);
		ms->allvisible_frac = rp > 0 ? (double) vis / rp : 0; ms->clean_frac = rp > 0 ? (double) cln / ((rp + SIFT_SB_PAGES - 1) / SIFT_SB_PAGES) : 0;
	} else sift_cwbuf_summary((*arg_p0), (*arg_p1), &(*arg_u640), &(*arg_u641));
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_command, (int32 arg_i320, uint32 *arg_u320, bool *arg_b0, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k < 5) (*arg_u320) = k == 0 ? GetCurrentCommandId(true) : k == 1 ? GetCurrentTransactionId() : k == 2 ? GetCurrentSubTransactionId() : k == 3 ? ReadNextTransactionId() : GetOldestNonRemovableTransactionId(NULL);
	else (*arg_b0) = TransactionIdIsCurrentTransactionId((*arg_u320));
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_query, (int32 arg_i320, void *arg_p0, void **arg_p1, void **arg_p2, void **arg_p3, void **arg_p4, bool *arg_b0, bool *arg_b1, uint32 *arg_u320, int32 *arg_i322, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0) {
		QueryDesc *qd = arg_p0; PlannedStmt *ps = qd->plannedstmt;
		(*arg_p1) = qd->estate; (*arg_p2) = ps->planTree; (*arg_p3) = ps->subplans; (*arg_p4) = ps;
		(*arg_b0) = ps->commandType != CMD_SELECT || ps->hasModifyingCTE; (*arg_b1) = ps->commandType == CMD_DELETE || ps->hasModifyingCTE;
	} else if (k == 1) {
		ModifyTable *mt = (arg_p0 != NULL && IsA(arg_p0, ModifyTable)) ? (ModifyTable *) arg_p0 : NULL;
		(*arg_b0) = mt != NULL && mt->onConflictAction != ONCONFLICT_NONE;
		(*arg_b1) = mt != NULL && (mt->operation == CMD_UPDATE || mt->operation == CMD_MERGE || mt->onConflictAction == ONCONFLICT_UPDATE);
		(*arg_u320) = mt != NULL && mt->operation == CMD_INSERT && mt->onConflictAction == ONCONFLICT_UPDATE ? rt_fetch(mt->nominalRelation, ((PlannedStmt *) (*arg_p1))->rtable)->relid : InvalidOid;
	} else if (k == 2) {
		PlannedStmt *ps = arg_p0; int n = sift_result_rel_count(ps), i = 0; Oid *arr = n > 0 ? palloc_array(Oid, n) : NULL;
		if (n > 0) sift_result_rel_collect(ps, arr, i); (*arg_p1) = arr; (*arg_i322) = n;
	} else if (k == 3) {
		(*arg_b0) = IsTransactionState() && ActivePortal != NULL;
		(*arg_b1) = (*arg_b0) && list_length(ActivePortal->stmts) == 1 && !(error_context_stack != NULL && error_context_stack->previous != NULL);
		(*arg_u320) = InvalidOid;
		if ((*arg_b1)) {
			PlannedStmt *ps = linitial_node(PlannedStmt, ActivePortal->stmts);
			if (ps->utilityStmt != NULL && IsA(ps->utilityStmt, CopyStmt) && ((CopyStmt *) ps->utilityStmt)->is_from)
				(*arg_u320) = RangeVarGetRelid(((CopyStmt *) ps->utilityStmt)->relation, NoLock, true);
		}
	} else {
		Relation tr = NULL; SysScanDesc sc = sift_host_oid_scan_begin(TriggerRelationId, TriggerRelidNameIndexId, Anum_pg_trigger_tgrelid, (*arg_u320), &tr);
		HeapTuple tp; bool found = false;
		while (!found && HeapTupleIsValid(tp = systable_getnext(sc))) {
			int16 t = ((Form_pg_trigger) GETSTRUCT(tp))->tgtype;
			found = TRIGGER_FOR_BEFORE(t) && !TRIGGER_FOR_ROW(t) && TRIGGER_FOR_INSERT(t);
		}
		systable_endscan(sc); table_close(tr, AccessShareLock); (*arg_b0) = found;
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_owner, (int32 arg_i320, void *arg_p0, void **arg_p1, int64 *arg_i640, bool *arg_b0, bool arg_b1, uint64 arg_u640, void **arg_p2, void **arg_p3, void **arg_p4, int32 arg_i322, int64 arg_i641, SiftErrBuf *err)) {
	int32 k = arg_i320; ResourceOwner saved = CurrentResourceOwner;
	if (arg_p0 != NULL) CurrentResourceOwner = arg_p0;
	PG_TRY(); {
		if (k == 0) (*arg_p1) = tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false, (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 3) / 1024), NULL, TUPLESORT_NONE);
		else if (k == 1) tuplesort_putdatum((*arg_p1), Int64GetDatum((*arg_i640)), false);
		else if (k == 2) ((*arg_b0) ? tuplesort_rescan : arg_b1 ? tuplesort_end : tuplesort_performsort)((*arg_p1));
		else if (k == 3) { Datum d = 0; bool isn = false; (*arg_b0) = tuplesort_getdatum((*arg_p1), true, false, &d, &isn, NULL); (*arg_i640) = DatumGetInt64(d); }
		else if (k == 4) {
			AttrNumber att[] = {1, 2, 3}; Oid ops[] = {Int8LessOperator, Int4LessOperator, Int8LessOperator}, coll[] = {InvalidOid, InvalidOid, InvalidOid}, tps[] = {INT8OID, INT4OID, INT8OID, BYTEAOID};
			bool nf[] = {false, false, false}; TupleDesc desc = CreateTemplateTupleDesc(4); bytea *img = palloc(VARHDRSZ + (Size) arg_u640);
			for (int i = 0; i < 4; i++) TupleDescInitEntry(desc, i + 1, "c", tps[i], -1, 0);
			sift_tupdesc_finalize(desc); SET_VARSIZE(img, VARHDRSZ + (Size) arg_u640);
			(*arg_p2) = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual); (*arg_p3) = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple); (*arg_p4) = img;
			(*arg_p1) = tuplesort_begin_heap(desc, 3, att, ops, coll, nf, (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 3) / 1024), NULL, (*arg_b0) ? TUPLESORT_RANDOMACCESS : TUPLESORT_NONE);
		} else if (k == 5) {
			TupleTableSlot *put = (*arg_p2);
			if (arg_u640 > 0 && (*arg_p4) != NULL) memcpy(VARDATA((bytea *) (*arg_p3)), (*arg_p4), (Size) arg_u640);
			ExecClearTuple(put); put->tts_values[0] = Int64GetDatum((*arg_i640)); put->tts_values[1] = Int32GetDatum(arg_i322); put->tts_values[2] = Int64GetDatum(arg_i641); put->tts_values[3] = PointerGetDatum((*arg_p3));
			memset(put->tts_isnull, false, 4); ExecStoreVirtualTuple(put); tuplesort_puttupleslot((*arg_p1), put);
		} else {
			bool isn = false; (*arg_b0) = tuplesort_gettupleslot((*arg_p1), true, false, (*arg_p2), NULL);
			if ((*arg_b0) && arg_u640 > 0 && (*arg_p3) != NULL) memcpy((*arg_p3), VARDATA_ANY(DatumGetByteaPP(slot_getattr((*arg_p2), 4, &isn))), (Size) arg_u640);
		}
	} PG_FINALLY(); { CurrentResourceOwner = saved; } PG_END_TRY();
} SIFT_PG_END
