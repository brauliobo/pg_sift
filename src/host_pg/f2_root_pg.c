/* host_pg/f2_root_pg.c - Thin SIFT_HOST_TRY PG leaf dispatcher for cache/meta/plan/cost/rel/track. */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "postgres.h"
#include "storage/lock.h"
#include "utils/timestamp.h"
#include "access/heapam.h"
#include "common/percentrepl.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "storage/bulk_write.h"
#include "utils/fmgroids.h"
#include "utils/selfuncs.h"
#include "agg/cost/card.h"
#include "agg/stats.h"
#include "agg/vexpr.h"
#include "col/am/int.h"
#include "col/am/preds.h"
#include "col/am/track.h"
#include "col/cluster.h"
#include "col/f2/cache_int.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/derived/derived.h"
#include "col/f2/journal.h"
#include "col/f2/key_sig.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/point_dir.h"
#include "col/f2/root_rs_ffi.h"
#include "col/f2/scan/ord_stream.h"
#include "col/f2/vacuum/run.h"
#include "col/track_hear.h"
#include "core/catmemo.h"
#include "core/catname.h"
#include "core/extlock.h"
#include "core/f2/gate.h"
#include "core/f2/inspect.h"
#include "core/inspect.h"
#include "core/quarantine/quarantine.h"
#include "core/restrict.h"
#include "core/sql/api.h"
#include "core/steps.h"
#include "core/wal_conflict.h"
#include "host_pg/ffi_pg.h"

#ifdef SIFT_TESTING
#define F2R_STRESS sift_cache_stress
#define F2R_LEGACY sift_test_legacy_part_tail
#define F2R_NO_TRK sift_test_no_track
#define F2R_NO_ROOT sift_test_no_chain_root
#define F2R_MUTED(e) ((e)->muted)
#define F2R_MUTE(e) (((SiftColTrackEntry *) (e))->muted = true)
#define F2R_HOLD(g) sift_test_hold(g)
#else
#define F2R_STRESS false
#define F2R_LEGACY false
#define F2R_NO_TRK false
#define F2R_NO_ROOT false
#define F2R_MUTED(e) false
#define F2R_MUTE(e) ((void) 0)
#define F2R_HOLD(g) ((void) 0)
#endif
#define CP_SLAY(dst, src) ((dst)->has_entity_month = (src)->has_entity_month, (dst)->has_dsets = (src)->has_dsets, (dst)->ndims = (src)->ndims, memcpy((dst)->dims, (src)->dims, sizeof((src)->dims)), (dst)->nrollups = (src)->nrollups, memcpy((dst)->rollups, (src)->rollups, sizeof((src)->rollups)), (dst)->has_em_day_masks = (src)->has_em_day_masks, (dst)->nlist_cubes = (src)->nlist_cubes, memcpy((dst)->list_cubes, (src)->list_cubes, sizeof((src)->list_cubes)))

typedef struct F2rCall
{
	void	   *p[8];
	int64		i[6];
	uint64		u[6];
	bool		b[4];
} F2rCall;
typedef union F2rBits
{
	double		f;
	uint64		u;
} F2rBits;
typedef struct PAutoCandInfo
{
	AttrNumber	hatt;
	bool		is_time, is_fk, is_unique;
	char		name[68];
} PAutoCandInfo;
typedef struct PColDefInfo
{
	int16		id, parent;
	uint8		kind, store;
	uint16		flags;
	int16		attno;
	uint8		col_type, scale, lanes, lane;
	bool		has_kinds, is_present;
	const char *name, *path;
	Oid			typid;
} PColDefInfo;
typedef struct PRelBuildCtx
{
	SiftF2Rel  *cached;
	MemoryContext indexcxt;
	int			ncols, schema_ncols, nscope, scope_time_leaf;
	bool		preagg;
	const SiftPreaggDecl *preagg_decl;
	void	   *kll_ptr;
	int			ko_n;
	uint8		ko_flags[SIFT_KEY_ORDER_MAX];
	const char *ko_names[SIFT_KEY_ORDER_MAX];
	const char *rel_name, *skip_opt;
	int			epoch_kind;
	uint32		epoch_mult;
} PRelBuildCtx;

static inline uint64 f64u(double v) { return ((F2rBits) {.f = v}).u; }
static inline double u64f(uint64 u) { return ((F2rBits) {.u = u}).f; }
static inline uint64 su4(uint64 *o, uint64 a, uint64 b, uint64 d, uint64 e) { return (o[0] = a, o[1] = b, o[2] = d, o[3] = e, a); }
static inline int64 si4(int64 *o, int64 a, int64 b, int64 d, int64 e) { return (o[0] = a, o[1] = b, o[2] = d, o[3] = e, a); }
static inline bool sb4(bool *o, bool a, bool b, bool d, bool e) { return (o[0] = a, o[1] = b, o[2] = d, o[3] = e, a); }
static inline void *sp4(void **o, void *a, void *b, void *d, void *e) { return (o[0] = a, o[1] = b, o[2] = d, o[3] = e, a); }

#ifdef SIFT_TESTING
SiftPlanCacheStats sift_plan_cache_stats;
bool		sift_test_legacy_part_tail = false;
extern SiftStatus sift_f2r_sql_rs(int32 id, FunctionCallInfo fcinfo, Datum *out, bool *isnull, SiftErrBuf *err);
static Datum
f2r_test_sql(int32 id, FunctionCallInfo fcinfo)
{
	Datum		out = 0;
	bool		isnull = false;
	SIFT_RS_CALL(NULL, sift_f2r_sql_rs(id, fcinfo, &out, &isnull, &_sift_eb));
	if (isnull)
		PG_RETURN_NULL();
	return out;
}
#define F2R_T(fn, id) PG_FUNCTION_INFO_V1(fn); Datum fn(PG_FUNCTION_ARGS) { return f2r_test_sql((id), fcinfo); }
F2R_T(sift_test_f2_init_fork_hash_agrees, 2)
F2R_T(sift_test_f2_write_cells, 3)
F2R_T(sift_test_f2_track_seal_step, 4)
F2R_T(sift_test_f2_track_seal_step_at, 5)
F2R_T(sift_test_f2_track_xid, 6)
#endif

extern uint64 sift_f2s3_cache_oldest_rs(void *ctx);
extern bool sift_f2s3_cache_evict_one_rs(void *ctx);
extern void sift_f2s3_cache_evict_all_rs(void *ctx);
extern Size sift_f2s3_cache_bytes_rs(void *ctx);
extern SiftStatus sift_f2s3_meta_validate_rs(const uint8 *page_data, bool is_derived, SiftErrBuf *err);
extern void sift_f2s3_meta_seal_xact_cb_rs(int event);
extern void sift_f2s3_index_choices_rs(Relation rel, void *rsi, const char *qname, bool is_index);
extern Datum sift_f2s3_col_clustering_sql_rs(FunctionCallInfo fcinfo, Oid relid, double width);
extern void sift_f2s3_relops_xact_cb_rs(int event);
extern void sift_f2s3_relops_subxact_cb_rs(int event, SubTransactionId my_subid, SubTransactionId parent_subid);
extern void sift_f2s3_ord_withhold_rs(PlannerInfo *root, RelOptInfo *rel);
extern void sift_f2s3_ord_pathlist_rs(PlannerInfo *root, RelOptInfo *rel);

static SiftCacheCounts f2s3_plan_counts;
static const SiftCacheKind f2s3_plan_kind = {"col_f2_part_cache", sift_f2s3_cache_oldest_rs, sift_f2s3_cache_evict_one_rs, sift_f2s3_cache_evict_all_rs, &f2s3_plan_counts, sift_f2s3_cache_bytes_rs};
static set_rel_pathlist_hook_type prev_pathlist_hook;
static SiftCatMemo trk_memo_ring;
static void (*trk_xact_cb_fn) (void);
static void (*trk_subxact_cb_fn) (SubTransactionId);

static void
meta_validate(Relation rel, Page page, bool for_write)
{
	SiftAmKind	am = sift_derived_kind(rel->rd_rel->relam);
	(void) sift_store_open_meta(rel, page, sift_am_is_derived(am) ? am : (am = rel->rd_rel->relkind == RELKIND_INDEX ? SIFT_AM_COL : SIFT_AM_TABLE), sizeof(SiftColMetaPageData), for_write);
	SIFT_RS_CALL(rel, sift_f2s3_meta_validate_rs((const uint8 *) SiftPageGetData(page), sift_am_is_derived(am), &_sift_eb));
}

static Buffer
lock_meta(Relation rel, int lockmode, bool recheck pg_attribute_unused())
{
	Buffer		buf;
	uint32		holdoff;
	Assert(!sift_extension_any_held());
	(lockmode == SIFT_BUF_LOCK_EXCLUSIVE ? (sift_col_meta_plan_cache_invalidate(&rel->rd_locator), 0) : 0, sift_standby_recycled_attach(), buf = sift_blk_pin(rel, SIFT_METAPAGE_BLKNO));
#ifdef SIFT_TESTING
	if (recheck)
		SIFT_F2_GATE(SIFT_F2_GATE_LOCATE_META);
#endif
	(holdoff = InterruptHoldoffCount, sift_pg_lock_buffer(buf, lockmode));
	PG_TRY();
	{
		meta_validate(rel, BufferGetPage(buf), lockmode == SIFT_BUF_LOCK_EXCLUSIVE);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return buf;
}

Buffer sift_col_meta_lock(Relation rel, int lockmode) { return lock_meta(rel, lockmode, false); }
static void meta_seal_xact_cb(XactEvent e, void *a pg_attribute_unused()) { sift_f2s3_meta_seal_xact_cb_rs((int) e); }
static void relops_xact_cb(XactEvent e, void *a pg_attribute_unused()) { sift_f2s3_relops_xact_cb_rs((int) e); }
static void relops_subxact_cb(SubXactEvent e, SubTransactionId my, SubTransactionId par, void *a pg_attribute_unused()) { sift_f2s3_relops_subxact_cb_rs((int) e, my, par); }
static void trk_xact_hook(XactEvent e pg_attribute_unused(), void *a pg_attribute_unused()) { if (trk_xact_cb_fn) trk_xact_cb_fn(); }
static void trk_subxact_hook(SubXactEvent e, SubTransactionId s, SubTransactionId p pg_attribute_unused(), void *a pg_attribute_unused()) { if (e == SUBXACT_EVENT_ABORT_SUB && trk_subxact_cb_fn) trk_subxact_cb_fn(s); }
static bool ord_is_time(Oid t) { return t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID; }
static bool ord_key_type(Oid t) { return t == INT2OID || t == INT4OID || t == INT8OID || ord_is_time(t); }
static void ord_withhold_unmatched(PlannerInfo *root, Oid relid pg_attribute_unused(), RelOptInfo *rel) { sift_f2s3_ord_withhold_rs(root, rel); }
SIFT_REL_INFO_HOOK(ord_plan, ord_withhold_unmatched)
static void ord_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte) { (void) (prev_pathlist_hook ? (prev_pathlist_hook(root, rel, rti, rte), 0) : 0, SIFT_ROWCOMPARE_INDEX_QUALS ? (sift_f2s3_ord_pathlist_rs(root, rel), 0) : 0); }
void sift_f2_ord_plan_init(void) { (ord_plan_install(), prev_pathlist_hook = set_rel_pathlist_hook, set_rel_pathlist_hook = ord_pathlist); }
static void fill_def_info(Relation rel, const SiftColDef *d, PColDefInfo *o) { *o = (PColDefInfo) {d->id, d->parent, d->kind, d->store, d->flags, d->attno, d->type, d->scale, d->lanes, d->lane, d->path && sift_col_def_has_kinds(d), d->path && sift_col_def_is_present(d), d->name, d->path, (rel && d->attno > 0) ? TupleDescAttr(RelationGetDescr(rel), d->attno - 1)->atttypid : InvalidOid}; }
Datum sift_f2_col_clustering(PG_FUNCTION_ARGS) { return sift_f2s3_col_clustering_sql_rs(fcinfo, PG_GETARG_OID(0), PG_GETARG_FLOAT8(1) / 100.0); }

Datum
sift_f2_index_choices(PG_FUNCTION_ARGS)
{
	SiftApiRel	r = sift_api_open(PG_GETARG_OID(0), AccessShareLock);
	(InitMaterializedSRF(fcinfo, 0), sift_api_check_desc(((ReturnSetInfo *) fcinfo->resultinfo)->setDesc, (const Oid[9]){TEXTOID, TEXTOID, TEXTOID, TEXTOID, TEXTOID, TEXTOID, TEXTOID, TEXTOID, TEXTOID}, 9, 9), sift_f2s3_index_choices_rs(r.rel, fcinfo->resultinfo, quote_identifier(RelationGetRelationName(r.rel)), r.am == SIFT_API_COL), sift_api_close(&r, AccessShareLock));
	PG_RETURN_NULL();
}

static bool
ord_copy_cb(TupleTableSlot *slot, int range, void *arg)
{
	F2rCall    *c = arg;
	bool		ft;
	HeapTuple	t = ExecFetchSlotHeapTuple(slot, false, &ft);
	Size		bytes = HEAPTUPLESIZE + t->t_len;
	return (c->i[0] != range ? (c->u[2] = (c->i[0] = range, 0)) : 0, (c->u[2] + bytes <= c->u[1]) ? (((SiftColSampleRow *) c->p[2])[((SiftColSample *) c->p[1])->nrows++] = (c->u[2] += bytes, (SiftColSampleRow) {heap_copytuple(t), range}), 0) : 0, ft ? (heap_freetuple(t), true) : true);
}

static List *
cost_clauses_on(const IndexPath *path, int col)
{
	List	   *l = NIL;
	foreach_node(IndexClause, ic, path->indexclauses)
		if (ic->indexcol == col)
			l = lappend(l, ic->rinfo);
	return l;
}

static double
cost_prefix_sel(PlannerInfo *root, const IndexPath *path, const SiftColSchema *sc, const uint16 *leaves, int n)
{
	List	   *p = NIL, *cl;
	for (int i = 0; i < n && (cl = cost_clauses_on(path, sc->cols[leaves[i]].attno - 1)) != NIL; i++)
		p = list_concat(p, cl);
	return p == NIL ? 1.0 : clauselist_selectivity(root, p, path->indexinfo->rel->relid, JOIN_INNER, NULL);
}

static bool
trk_extract_leaf(Relation index, Relation heap, HeapTuple tup, const ItemPointerData *tid, SiftCell *cells, bool direct, const AttrNumber *iatt, const AttrNumber *hatt, IndexInfo *info, EState *estate, TupleTableSlot *slot, ExprState *pred, uint8 *key, SiftL0Bounds *row_b)
{
	const SiftF2Rel *f = sift_f2_rel(index);
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS], held = true;
	if (direct)
	{
		for (int k = 0; k < f->nkey; k++)
			values[iatt[k] - 1] = heap_getattr(tup, hatt[k], RelationGetDescr(heap), &isnull[iatt[k] - 1]);
		return (sift_f2_key_of(sift_col_rel(index), f, cells, tid, values, isnull, key), row_b ? (sift_f2_href_tuple_bounds(index, heap, tup, key, row_b), true) : true);
	}
	{
		ExprContext *ec = GetPerTupleExprContext(estate);
		return (ec->ecxt_scantuple = ExecStoreHeapTuple(tup, slot, false), (held = !pred || ExecQual(pred, ec)) ? (FormIndexDatum(info, slot, estate, values, isnull), sift_f2_key_of(sift_col_rel(index), f, cells, tid, values, isnull, key), row_b ? (sift_f2_href_row_bounds(index, values, isnull, key, row_b), 0) : 0) : 0, ExecClearTuple(slot), ResetExprContext(ec), held);
	}
}

static int
f2r_exec(int32 op, F2rCall *c)
{
	Relation	rel = c->p[0];
	switch (op)
	{
		case 1:
#ifdef SIFT_TESTING
			if (c->i[0] >= 0 && c->i[0] <= 4)
				*(int64 *[5]){&sift_plan_cache_stats.hits, &sift_plan_cache_stats.refreshes, &sift_plan_cache_stats.builds, &sift_plan_cache_stats.private_builds, &sift_plan_cache_stats.partlists_read}[c->i[0]] += c->i[1];
#endif
			return 0;
		case 2:
			if (c->i[0] == 8)
				sift_stat_add(SIFT_STAT_LEAF_DIR_READ, 1);
#ifdef SIFT_TESTING
			else if (c->i[0] >= 1 && c->i[0] <= 5)
				sift_phase_visit(((const SiftResourceId[5]){sift_resource_id(core_cache_eviction, fingerprint_visits, count), sift_resource_id(core_cache_snapshot, admit_directory_visits, count), sift_resource_id(core_cache_snapshot, load_visits, count), sift_resource_id(core_cache_eviction, plan_scope_map_get_visits, count), sift_resource_id(core_cache_eviction, plan_scope_map_put_visits, count)})[c->i[0] - 1]);
			else if (c->i[0] == 6 || c->i[0] == 7)
				sift_steps[c->i[0] == 6 ? SIFT_STEP_UNIQUE_WARM_FP_PART : SIFT_STEP_SCOPE_MAP_COMPARE] += c->u[0];
#endif
			return 0;
		case 3: return (su4(c->u, rel->rd_locator.spcOid, rel->rd_locator.dbOid, rel->rd_locator.relNumber, SharedInvalidMessageCounter), c->u[4] = GetCurrentCommandId(false), c->p[1] = sift_col_plan_memo(&c->u[5]), sb4(c->b, rel->rd_index && rel->rd_index->indisunique, F2R_STRESS, false, false), 0);
		case 4: return (c->p[0] = sift_cache_create_context("sift cache plan snapshots"), sift_cache_register(&f2s3_plan_kind), 0);
		case 5: return (c->b[1] = sift_cache_counted(&f2s3_plan_counts, c->b[0]), sift_cache_stats_note(SIFT_CACHE_CLS_PLAN, c->b[0]), 0);
		case 9: return c->i[0] == 0 ? (sift_cache_adopt_in(c->p[0], c->p[1]), 0) : c->i[0] <= 3 ? ((c->i[0] == 1 ? sift_cache_delete_context : c->i[0] == 2 ? sift_cache_resync_context : sift_cache_retire_context)(c->p[0]), 0) : (c->b[0] = c->i[0] == 4 ? sift_cache_commit() : sift_cache_room((Size) (uintptr_t) c->p[0]), 0);
		case 10: return (su4(c->u, sizeof(SiftPlanScopeMap), sizeof(SiftPreaggCubeDesc), 0, 0), 0);
		case 11: return (c->b[0] = ((const SiftPlanScopeMap *) c->p[0])->loaded, su4(c->u, ((const SiftPlanScopeMap *) c->p[0])->scope_ord, ((const SiftPlanScopeMap *) c->p[0])->meta_gen, 0, 0), 0);
		case 12:
		case 13:
			{
				SiftPlanScopeMap *m = c->p[0];
				SiftF2ScopeLayout *d = c->p[2];
				if (op == 12 && (!m->loaded || m->scope_ord != (int) c->i[0] || m->meta_gen != c->u[0]))
					return 0;
				op == 12 ? (sb4(c->b, true, m->has_base_bins, false, false), c->u[1] = m->schema_hash, *(SiftScopeMapMeasures *) c->p[1] = m->maps, c->p[3] ? (*(SiftScopeBaseBins *) c->p[3] = m->base_bins, 0) : 0) : (*m = (SiftPlanScopeMap) {.scope_ord = (uint16) c->i[0], .loaded = true, .meta_gen = c->u[0], .schema_hash = (uint32) c->u[1], .maps = *(const SiftScopeMapMeasures *) c->p[1], .has_base_bins = c->b[0]}, c->p[3] ? (m->base_bins = *(const SiftScopeBaseBins *) c->p[3], 0) : 0);
				if (d && op == 12)
				{
					(CP_SLAY(d, m), d->ring_cols = NULL);
					for (int q = 0; q < m->nrings; q++)
						d->ring_cols = bms_add_member(d->ring_cols, m->ring_cols[q]);
				}
				else if (d)
				{
					CP_SLAY(m, d);
					for (int k = -1; (k = bms_next_member(d->ring_cols, k)) >= 0 && m->nrings < SIFT_SCOPE_TOPK_RINGS_CAP;)
						m->ring_cols[m->nrings++] = k;
				}
				return 0;
			}
#ifdef SIFT_TESTING
		case 18:
			{
				FunctionCallInfo fcinfo = c->p[0];
				if (c->i[0] == 4)
				{
					Buffer		buf = ReadBufferExtended(c->p[1] = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock), INIT_FORKNUM, SIFT_METAPAGE_BLKNO, RBM_NORMAL, NULL);
					return (LockBuffer(buf, BUFFER_LOCK_SHARE), c->u[0] = SIFT_COL_META(BufferGetPage(buf))->schema_hash, UnlockReleaseBuffer(buf), 0);
				}
				if (c->i[0] == 5 || c->i[0] == 11)
					return c->i[0] == 5 ? (c->b[0] = PG_GETARG_BOOL(0), 0) : (c->p[1] = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock), sp4(c->p + 2, table_open(((Relation) c->p[1])->rd_index->indrelid, AccessShareLock), GetActiveSnapshot(), NULL, NULL), 0);
				if (c->i[0] == 8 && (PG_ARGISNULL(0) || PG_ARGISNULL(1)))
					return (c->b[0] = true, 0);
				{
					Oid			ioid = sift_rel_must_exist(PG_GETARG_OID(0)), hoid = c->i[0] == 8 ? IndexGetRelation(ioid, true) : InvalidOid;
					return (sp4(c->p + 1, index_open(ioid, AccessShareLock), OidIsValid(hoid) ? try_table_open(hoid, AccessShareLock) : NULL, NULL, NULL), c->b[1] = c->i[0] == 8 ? PG_GETARG_BOOL(1) : false, c->i[1] = c->i[0] == 7 ? (PG_GETARG_INT64(1) >= 0 ? GetCurrentTimestamp() - PG_GETARG_INT64(1) * USECS_PER_SEC : 0) : (PG_ARGISNULL(2) ? 0 : PG_GETARG_TIMESTAMPTZ(2)), 0);
				}
			}
#endif
		case 19:
			if (c->i[0] == 4)
			{
				Relation	idx;
				sift_inspect_expect((Oid) c->u[0], "sift_col", NULL);
				if (!(idx = sift_try_open_index((Oid) c->u[0], AccessShareLock)))
					sift_rel_missing((Oid) c->u[0]);
				return (sift_check_inspect(RelationGetRelid(idx)), sift_inspect_require_ready(idx), c->p[0] = idx, 0);
			}
			return (c->i[0] == 0 || c->i[0] == 2) ? (c->p[0] = try_index_open((Oid) c->u[0], c->i[0] == 2 ? AccessShareLock : NoLock), 0) : (index_close(rel, c->i[0] == 3 ? AccessShareLock : NoLock), 0);
		case 20: return ((c->b[0] ? UnregisterXactCallback : RegisterXactCallback)(meta_seal_xact_cb, NULL), 0);
		case 21:
			if (c->i[0] == 0 && (c->b[0] = TransactionIdIsValid(GetTopTransactionIdIfAny())))
			{
				HeapTuple	tuple;
				CommandCounterIncrement();
				if (HeapTupleIsValid(tuple = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((Oid) c->u[0]))))
				{
					Oid			hoid = ((Form_pg_index) GETSTRUCT(tuple))->indisvalid ? ((Form_pg_index) GETSTRUCT(tuple))->indrelid : InvalidOid;
					(ReleaseSysCache(tuple), (c->b[2] = !OidIsValid(hoid)), OidIsValid(hoid) ? (sp4(c->p, table_open(hoid, AccessShareLock), index_open((Oid) c->u[0], AccessShareLock), NULL, NULL), c->b[1] = sift_maint_workers_disabled(), c->u[2] = GetTopTransactionId(), 0) : 0);
				}
			}
			return c->i[0] == 1 ? (c->b[0] = TransactionIdPrecedes((TransactionId) c->u[0], GetOldestNonRemovableTransactionId(rel)), 0) : c->i[0] == 3 ? (index_close(c->p[1], AccessShareLock), table_close(rel, AccessShareLock), 0) : c->i[0] == 4 ? (LockRelationOid(RelationGetRelid(rel), ShareRowExclusiveLock), PushActiveSnapshot(GetTransactionSnapshot()), 0) : c->i[0] == 5 ? (PopActiveSnapshot(), 0) : 0;
		case 22: return (c->u[0] = RelationGetRelid(rel), 0);
		case 24: return (sift_format_write_ceiling >= SIFT_F2_FMT_2_4 && sift_format_version >= SIFT_F2_FMT_2_4 && RelationGetNumberOfBlocks(rel) && sift_meta_is_f2(rel)) ? (c->u[0] = (c->b[0] = true, sift_meta_resolve_minor(rel)), 0) : 0;
		case 26: return (su4(c->u, rel->rd_locator.spcOid, rel->rd_locator.dbOid, rel->rd_locator.relNumber, 0), c->b[0] = rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP, 0);
		case 27:
			if (c->i[0] == 0)
			{
				Buffer		buf = lock_meta(rel, SIFT_BUF_LOCK_SHARE, true);
				return (c->u[0] = SIFT_COL_META(BufferGetPage(buf))->manifest_version, UnlockReleaseBuffer(buf), 0);
			}
			if (c->i[0] == 1 || c->i[0] == 9)
			{
				Buffer		buf = c->i[0] == 9 ? (sift_standby_recycled_attach(), ReadBuffer(rel, SIFT_METAPAGE_BLKNO)) : ReadBuffer(rel, SIFT_METAPAGE_BLKNO);
				return !(c->b[0] = c->i[0] == 1 ? ConditionalLockBuffer(buf) : sift_blk_share_now(buf)) ? (ReleaseBuffer(buf), 0) : (meta_validate(rel, BufferGetPage(buf), c->i[0] == 1), c->i[1] = buf, 0);
			}
			if (c->i[0] == 3 && rel->rd_rel->relpersistence == RELPERSISTENCE_UNLOGGED)
			{
				Buffer		ib = ReadBufferExtended(rel, INIT_FORKNUM, SIFT_METAPAGE_BLKNO, RBM_NORMAL, NULL);
				LockBuffer(ib, BUFFER_LOCK_EXCLUSIVE);
				START_CRIT_SECTION();
				(SIFT_COL_META(BufferGetPage(ib))->schema_hash = (uint32) c->u[0], sift_meta_seal(BufferGetPage(ib), SIFT_COL_META(BufferGetPage(ib))->common.struct_size), MarkBufferDirty(ib), log_newpage_buffer(ib, true));
				END_CRIT_SECTION();
				return (UnlockReleaseBuffer(ib), 0);
			}
			if (c->i[0] == 5)
			{
				BulkWriteState *bulk = smgr_bulk_start_smgr(c->b[1] ? RelationGetSmgr(rel) : (SMgrRelation) c->p[0], c->b[1] ? INIT_FORKNUM : (ForkNumber) c->i[1], c->b[0]);
				BulkWriteBuffer buf[SIFT_FIRST_SLAB_BLKNO + SIFT_FIRST_SLAB_BLOCKS];
				for (BlockNumber b = 0; b < lengthof(buf); b++)
					memset((buf[b] = smgr_bulk_get_buf(bulk))->data, 0, BLCKSZ);
				((void (*)(Page, Page, Page, const void *)) c->p[1])(buf[SIFT_METAPAGE_BLKNO]->data, buf[SIFT_FIRST_SLAB_BLKNO]->data, buf[SIFT_FSM_BLKNO]->data, c->p[2]);
				for (BlockNumber b = 0; b < lengthof(buf); b++)
					smgr_bulk_write(bulk, b, buf[b], true);
				return (smgr_bulk_finish(bulk), 0);
			}
			if (c->i[0] == 8)
			{
				const ErrorData *e = c->p[0];
				char		buf[SIFT_COL_MAINT_ERR_LEN * 2];
				const char *src = e->detail && e->detail[0] && snprintf(buf, sizeof(buf), "%s: %s", e->message, e->detail) > 0 ? buf : e->message;
				return (c->u[1] = (uint32) e->sqlerrcode, c->i[1] = GetCurrentTimestamp(), memcpy(c->p[1], src, pg_mbcliplen(src, strlen(src), (int) c->u[0] - 1)), 0);
			}
			return c->i[0] == 4 ? (sift_blk_extend_logged(rel, (BlockNumber) c->u[0]), 0) : c->i[0] == 6 ? (su4(c->u, sift_am_is_derived((SiftAmKind) c->i[1]) ? (uint16) sift_format_write_ceiling : sift_new_relation_format_minor(), BLCKSZ, 0, 0), c->b[0] = !F2R_LEGACY, 0) : c->i[0] == 10 ? (c->i[1] = GetCurrentTimestamp(), sb4(c->b, RecoveryInProgress(), rel->rd_rel->relam == sift_catalog()->proj_am || rel->rd_rel->relam == sift_catalog()->preagg_am || rel->rd_rel->relam == sift_catalog()->scope_am, false, false), 0) : (c->i[0] == 11 && sift_maint_table()) ? (sift_maint_clear_job_err(sift_maint_table(), MyDatabaseId, RelationGetRelid(rel), SIFT_MK_DERIVED_REFRESH), 0) : 0;
		case 30: return (c->i[0] = (int) sift_limit(f2_leaves, SIFT_F2_MAX_COLS), 0);
		case 31:
			{
				const char *pa = sift_col_options_preagg(rel), *bad;
				SiftPreaggDecl decl;
				bool		off;
				return (sift_col_parse_compression(rel, c->p[3], ((SiftColRel *) c->p[1])->schema->ncols, NULL), (bad = sift_preagg_decl_parse(pa, ((SiftColRel *) c->p[1])->schema, true, &decl, &off)) ? (sift_col_option_error("preagg", pa, bad), 0) : 0);
			}
		case 32:
		case 39:
			{
				static bool hooked = false;
				return ((op == 32 && !hooked && (hooked = true)) ? (sift_xact_callback(relops_xact_cb, NULL), sift_subxact_callback(relops_subxact_cb, NULL), 0) : 0, op == 32 ? (sift_xact_touch(), 0) : 0, su4(c->u, RelationGetRelid(rel), GetCurrentSubTransactionId(), 0, 0), 0);
			}
		case 34: return (rel->rd_rel->relkind != RELKIND_PARTITIONED_INDEX && RelationGetNumberOfBlocks(rel)) ? (c->u[0] = (c->b[0] = true, RelationGetRelid(rel)), 0) : 0;
		case 35:
			{
				const SiftColSchema *sc = c->p[0];
				SiftColDef *defs = memcpy(palloc(sc->ncols * sizeof(SiftColDef)), sc->cols, sc->ncols * sizeof(SiftColDef));
				size_t		tolen = strlen(c->p[2]);
				for (int i = 0; i < sc->ncols; i++)
					if (defs[i].attno == (int) c->i[0] && strncmp(defs[i].path, c->p[2], tolen) == 0)
						defs[i].path = psprintf("%s%s", (const char *) c->p[1], defs[i].path + tolen);
				return (su4(c->u, sift_cschema_create(CurrentMemoryContext, defs, sc->ncols)->hash, sc->hash, 0, 0), 0);
			}
		case 36: return !(c->b[0] = sift_f2_holds_rows(rel)) ? (c->u[0] = sift_col_rel(rel)->schema->hash, 0) : 0;
		case 37: return (CacheInvalidateRelcache(rel), 0);
		case 38: return (sift_col_warn_f2_deprecated_relopts(rel, (Datum) c->u[0]), sift_list_lookup_journal_alter(rel, (Datum) c->u[0]), sift_list_lookup_reset(rel, (Datum) c->u[0]), sift_col_alter_reconcile(rel), 0);
		case 40: return (fill_def_info(NULL, c->b[0] ? &((const SiftColSchema *) c->p[0])->cols[c->i[0]] : (const SiftColDef *) c->p[0], c->p[1]), 0);
		case 42:
			if (((const SiftColRel *) c->p[1])->nscope > 0)
			{
				const SiftColRel *r = c->p[1];
				const SiftColDef *defs = r->schema->cols, *d0;
				int			att = defs[r->scope_leaf[0]].attno, tm;
				Oid			t;
				if (rel->rd_index->indkey.values[att - 1] > 0 && r->nleaves[att] > 0 && (d0 = &defs[r->first[att]])->path[0] == '\0' && d0->lanes <= 1 && d0->kind == SIFT_COLK_SCALAR && (d0->store == SIFT_COLS_INT || (d0->store == SIFT_COLS_STR && d0->lane == 0 && d0->parent < 0 && !(d0->flags & (SIFT_COLD_ASTEXT | SIFT_COLD_DERIVED | SIFT_COLD_LOSSY)) && ((t = TupleDescAttr(RelationGetDescr(rel), d0->attno - 1)->atttypid) == TEXTOID || t == VARCHAROID || t == UUIDOID))))
					c->p[2] = unconstify(char *, ((tm = sift_scope_time_leaf(defs, r->scope_first)) >= 0 && tm != d0->id && defs[tm].path[0] == '\0') ? psprintf("%s, %s", quote_identifier(d0->name), quote_identifier(defs[tm].name)) : quote_identifier(d0->name));
			}
			return 0;
		case 43:
			{
				PRelBuildCtx *ctx = c->p[1];
				/* check-memory: allow no lock or catalog read before last use */
				SiftColRel *r = sift_col_rel(rel);
				if ((ctx->cached = r->f2))
					return 0;
				{
					MemoryContext old = MemoryContextSwitchTo(rel->rd_indexcxt);
					SiftPreaggDecl *decl = palloc0(sizeof(*decl));
					bool		off, *is_json;
					const char *pa = sift_col_options_preagg(rel), *bad = sift_preagg_decl_parse(pa, r->schema, false, decl, &off), *ts, *terr;
					SiftF2KllCols kll;
					const SiftColOptions *o;
					PColDefInfo *defs;
					(bad ? (sift_col_option_error("preagg", pa, bad), 0) : 0, (bad = sift_preagg_buckets_parse(sift_col_options_buckets(rel), r->schema, false, decl)) ? (sift_col_option_error("buckets", sift_col_options_buckets(rel), bad), 0) : 0, ctx->preagg = !off && (sift_preagg_decl_any(decl) || sift_list_lookup_option(rel)), ctx->preagg_decl = sift_preagg_decl_any(decl) ? decl : NULL, sift_f2_kll_columns(rel, r, sift_col_options_sketches(rel), &kll), ctx->kll_ptr = kll.n > 0 ? memcpy(palloc(sizeof(kll)), &kll, sizeof(kll)) : NULL);
#ifdef SIFT_TESTING
					sift_col_test_inval(rel);
#endif
					(r = sift_col_rel(rel), o = sift_col_options(rel), ctx->indexcxt = rel->rd_indexcxt, ctx->ncols = r->nscope > 0 ? r->scope_first : r->schema->ncols, ctx->schema_ncols = r->schema->ncols, ctx->nscope = r->nscope, ctx->scope_time_leaf = r->nscope > 0 ? sift_scope_time_leaf(r->schema->cols, ctx->ncols) : -1, ctx->ko_n = o->ko_n, memcpy(ctx->ko_flags, o->ko_flags, sizeof(ctx->ko_flags)), ctx->rel_name = RelationGetRelationName(rel), ctx->skip_opt = sift_col_options_skip_index(rel));
					for (int k = 0; k < o->ko_n; k++)
						ctx->ko_names[k] = (const char *) o + o->ko_name[k];
					((terr = sift_epoch_parse(ts = sift_col_options_time_slice(rel), (SiftEpochKind *) &ctx->epoch_kind, &ctx->epoch_mult)) ? (sift_col_option_error("time_slice", ts, terr), 0) : 0, r->shred ? (sift_col_shred_keep_payloads(r->shred), 0) : 0, MemoryContextSwitchTo(old), defs = c->p[2] = palloc(Max(r->schema->ncols, 1) * sizeof(PColDefInfo)), is_json = c->p[3] = palloc(Max(r->schema->ncols, 1) * sizeof(bool)));
					for (int i = 0; i < r->schema->ncols; i++)
						(fill_def_info(rel, &r->schema->cols[i], &defs[i]), is_json[i] = r->json[r->schema->cols[i].attno]);
				}
				return 0;
			}
		case 44: return (sift_part_spec_stamp(&((SiftF2Rel *) c->p[1])->spec), sift_col_rel(rel)->f2 = c->p[1], 0);
		case 45: return (su4(c->u, sizeof(SiftPreaggDecl), sizeof(SiftF2KllCols), sizeof(SiftPartColIdentity), 0), 0);
		case 46:
			{
				const SiftColRel *r = c->p[0];
				const SiftF2Rel *f = c->p[1];
				SiftColValue *out = c->p[2];
				for (int k = 0; k < f->nkey; k++)
				{
					const SiftColDef *d = &r->schema->cols[f->key_cols[k]];
					if (!(out[k] = (SiftColValue) {.isnull = ((const bool *) c->p[5])[d->attno - 1]}).isnull)
						sift_col_datum_values(d, ((const Datum *) c->p[4])[d->attno - 1], r->name[d->attno], &out[k]);
				}
				return (c->u[0] = sift_f2_tid(c->p[3]), 0);
			}
		case 47:
			if (c->i[0] == 1)
			{
				MemoryContext old2 = MemoryContextSwitchTo(c->p[2]);
				Jsonb	   *doc = c->p[4] ? (Jsonb *) c->p[4] : DatumGetJsonbP(((const Datum *) c->p[3])[c->i[1]]);
				JsonbValue	jk = {.type = jbvString, .val.string = {.len = (int) c->u[0], .val = c->p[5]}};
				return (c->p[4] = doc, c->b[0] = !JB_ROOT_IS_OBJECT(doc) && findJsonbValueFromContainer(&doc->root, JB_FOBJECT | JB_FARRAY, &jk) != NULL, MemoryContextSwitchTo(old2), 0);
			}
			{
				MemoryContext rowcxt = c->p[2], old = MemoryContextSwitchTo(rowcxt);
				/* check-memory: allow no lock or catalog read before last use */
				SiftColRel *r = sift_col_rel(rel);
				const Datum *values = c->p[4];
				const bool *isnull = c->p[5];
				Datum	   *detoasted = palloc(Max(r->natts, 1) * sizeof(Datum));
				SiftColRow	row;
				uint64		det = 0;
#ifdef SIFT_TESTING
				bool		key_att[INDEX_MAX_KEYS] = {false};
				for (int k = 0; c->b[0] && k < ((SiftF2Rel *) c->p[1])->nkey; k++)
					key_att[r->schema->cols[((SiftF2Rel *) c->p[1])->key_cols[k]].attno - 1] = true;
#endif
				for (int a = 0; a < r->natts; a++)
					if ((detoasted[a] = values[a], !isnull[a] && r->attlen[a + 1] == -1 && (VARATT_IS_EXTERNAL(DatumGetPointer(values[a])) || VARATT_IS_COMPRESSED(DatumGetPointer(values[a])))))
					{
#ifdef SIFT_TESTING
						det += c->b[0] && !key_att[a];
#endif
						detoasted[a] = PointerGetDatum(PG_DETOAST_DATUM(values[a]));
					}
				(MemoryContextSwitchTo(old), sift_col_make_row(r = sift_col_rel(rel), (ItemPointer) c->p[3], detoasted, isnull, &row, rowcxt));
				for (int a = 1; a <= r->natts; a++)
					if (!r->json[a] && !isnull[a - 1] && row.val[r->first[a]].overflow && r->attlen[a] == -1)
						row.val[r->first[a]].xplen = VARSIZE_ANY(row.val[r->first[a]].xp = DatumGetPointer(detoasted[a - 1]));
				return (su4(c->u, sift_f2_tid(c->p[3]), det, 0, 0), c->b[1] = sift_test_no_roots, c->p[3] = detoasted, c->p[4] = r->schema, c->p[6] = row.val, c->p[7] = row.elem, 0);
			}
		case 48:
			if (c->i[0] == 0)
			{
				const SiftF2Rel *f = c->p[1] = sift_f2_rel(rel);
				return (si4(c->i + 1, f->spec.nsort, f->spec.time_cols[0], f->spec.time_cols[1], 0), c->u[0] = f->spec.nsort > 0 ? sift_f2_spec_key_sig(&f->spec) : 0, 0);
			}
			{
				/* check-memory: allow no lock or catalog read before last use */
				const SiftColRel *r = sift_col_rel(rel);
				const SiftColDef *d;
				Datum		dv;
				bool		dn;
				if ((int) c->i[1] >= r->schema->ncols || (d = &r->schema->cols[c->i[1]])->attno <= 0 || r->json[d->attno])
					return 0;
				if (c->b[0])
				{
					AttrNumber	ha = rel->rd_index->indkey.values[d->attno - 1];
					if (ha == InvalidAttrNumber)
						return (c->b[2] = true, 0);
					dv = heap_getattr(c->p[2], ha, RelationGetDescr((Relation) c->p[1]), &dn);
				}
				else
					dv = (dn = ((const bool *) c->p[4])[d->attno - 1], ((const Datum *) c->p[3])[d->attno - 1]);
				return (!(*(SiftColValue *) c->p[5] = (SiftColValue) {.isnull = dn}).isnull ? (sift_col_datum_values(d, dv, r->name[d->attno], c->p[5]), 0) : 0, c->b[1] = true, 0);
			}
		case 49: return (sp4(c->p + 3, sift_col_rel(rel), sift_col_rel_rowcxt(sift_col_rel(rel)), sift_stage_get(rel, &((const SiftF2Rel *) c->p[1])->spec), NULL), c->i[0] = (int) ((SiftTxnStage *) c->p[5])->row_source, c->u[0] = sift_f2_tid(c->p[2]), 0);
		case 60: return (c->i[0] = c->b[0] ? sift_col_rel(rel)->schema->ncols : 0, c->u[0] = RelationGetNumberOfBlocks(rel), 0);
		case 63: return (strlcpy(c->p[1], sift_col_def_has_path(&sift_col_rel(rel)->schema->cols[c->i[0]]) ? sift_col_rel(rel)->schema->cols[c->i[0]].path : NameStr(TupleDescAttr(rel->rd_att, sift_col_rel(rel)->schema->cols[c->i[0]].attno - 1)->attname), (Size) c->u[0]), 0);
		case 64: return (tuplestore_putvalues(((ReturnSetInfo *) c->p[0])->setResult, ((ReturnSetInfo *) c->p[0])->setDesc, (Datum[9]){CStringGetTextDatum(c->p[2]), CStringGetTextDatum("auto"), CStringGetTextDatum(c->p[3]), c->p[4] ? CStringGetTextDatum(c->p[4]) : 0, 0, CStringGetTextDatum(c->p[5]), c->p[6] ? CStringGetTextDatum(replace_percent_placeholders(c->p[6], "off", "s", c->p[1])) : 0, 0, CStringGetTextDatum("FORMAT.md")}, (bool[9]){false, false, false, !c->p[4], true, false, !c->p[6], true, false}), 0);
		case 66: return (c->b[0] = sift_col_rel(rel)->schema->cols[c->i[0]].store == SIFT_COLS_INT && sift_col_rel(rel)->schema->cols[c->i[0]].kind == SIFT_COLK_SCALAR && sift_col_rel(rel)->schema->cols[c->i[0]].lane == 0, 0);
		case 67: return (c->p[2] = sift_f2_pin_hold(sift_f2_scan_pin(rel, c->p[1], (uint32) c->u[0])), 0);
		case 68: return (sift_f2_pin_unhold(c->p[0]), 0);
		case 69:
			{
				SiftLeafClust lc = {0};
				return (c->b[0] ? (sift_col_leaf_clustering(c->p[2], c->i[2], c->i[3], u64f(c->u[0]), &lc), 0) : 0, sift_col_emit_clustering_row(c->p[0], c->p[1], (int) c->i[0], &sift_col_rel(c->p[1])->schema->cols[c->i[0]], c->i[1], &lc, c->b[0]), 0);
			}
		case 70:
			if (c->i[0] == 0)
			{
				SiftConnSpecs *sp = sift_conn_specs(c->p[1]);
				SiftConnParent rf[SIFT_CONN_MAX_CONNECTIONS];
				int			n = sift_conn_parents(rel, c->p[1], sp, rf);
				for (int i = 0; i < n; i++)
					(((Oid *) c->p[2])[i] = rf[i].table, ((Oid *) c->p[3])[i] = rf[i].index, ((AttrNumber *) c->p[4])[i] = get_attnum(rf[i].table, rf[i].spec->parent_key));
				return (sp ? (sift_conn_specs_free(sp), 0) : 0, c->i[1] = n, 0);
			}
			if (c->i[0] == 4)
			{
				Relation	pi = index_open((Oid) c->u[0], ShareUpdateExclusiveLock);
				return c->b[0] ? (!sift_col_track_on(pi) ? (sift_col_set_option(pi, "track_changes", get_attname(RelationGetRelid(rel), (AttrNumber) c->i[1], false)), 0) : 0, index_close(pi, NoLock), 0) : (c->p[1] = pi, 0);
			}
			return c->i[0] == 1 ? (c->p[0] = table_open((Oid) c->u[0], NoLock), c->p[1] = index_open((Oid) c->u[1], AccessShareLock), c->b[0] = sift_col_track_on(c->p[1]), 0) : c->i[0] == 2 ? (c->b[1] = c->b[0] ? (CheckRelationLockedByMe(rel, ShareRowExclusiveLock, true) || sift_col_hear_lock_briefly(RelationGetRelid(rel), ShareRowExclusiveLock)) : (CheckRelationLockedByMe(rel, ShareLock, true) || ConditionalLockRelationOid(RelationGetRelid(rel), ShareUpdateExclusiveLock)), 0) : (c->p[1] ? (index_close(c->p[1], c->b[0] ? AccessShareLock : NoLock), 0) : 0, rel ? (table_close(rel, NoLock), 0) : 0);
		case 71: return (strcmp(sift_col_options_connect(c->p[1]), "auto") == 0 ? (sift_conn_auto(rel, c->p[1]), 0) : 0, sift_conn_route_check_parents(rel, c->p[1], SIFT_FORMAT2_MAJOR), c->b[0] = OidIsValid(sift_col_ric_origin(c->p[1])), 0);
		case 72: return (sift_conn_resolve(rel, c->p[1]), 0);
		case 73: return (sift_phase_visit(sift_resource_id(col_journal_connect, needs_journal_visits, count)), c->i[0] == 0 ? (su4(c->u, RelationGetRelid((Relation) c->p[1]), RelationGetRelid(rel), 0, 0), sb4(c->b, sift_col_track_on(c->p[1]), OidIsValid(sift_col_ric_origin(c->p[1])), false, false), 0) : (c->u[0] = sift_col_swap_origin(rel, c->p[1], false), 0));
		case 74:
			if (c->i[0] == 0)
			{
				RelOptInfo *r = c->p[1];
				Oid			cam = sift_catalog()->col_am;
				int			n = list_length(r->indexlist), k = 0;
				void	  **arr = n > 0 ? palloc_array(void *, n) : NULL;
				foreach_node(IndexOptInfo, ii, r->indexlist)
					if (ii->relam == cam)
						arr[k++] = ii;
				return (c->p[2] = arr, c->p[3] = c->p[0] ? ((PlannerInfo *) c->p[0])->glob : NULL, c->i[1] = k, 0);
			}
			if (c->i[0] == 1)
			{
				IndexOptInfo *ii = c->p[0];
				Relation	idx = ii->hypothetical ? NULL : index_open(ii->indexoid, NoLock);
				return ((idx && sift_col_is_scope_journal(idx)) ? (ii->sortopfamily = (ii->amhasgettuple = ii->amhasgetbitmap = false, NULL), 0) : (ii->sortopfamily && (!idx || !sift_f2_native_order_matches(idx))) ? (ii->sortopfamily = NULL, 0) : 0, idx ? (index_close(idx, NoLock), 0) : 0);
			}
			if (c->i[0] == 3)
			{
				RelOptInfo *r = c->p[1];
				Oid			cam = sift_catalog()->col_am;
				int			np = list_length(r->pathlist), nr = list_length(r->baserestrictinfo), kp = 0, kr = 0;
				void	  **ps = np > 0 ? palloc_array(void *, np) : NULL, **rs = nr > 0 ? palloc_array(void *, nr) : NULL;
				foreach_ptr(Path, p, r->pathlist)
					if (IsA(p, IndexPath) && p->pathkeys && !p->param_info && ((const IndexPath *) p)->indexinfo->relam == cam)
						ps[kp++] = p;
				foreach_node(RestrictInfo, ri, r->baserestrictinfo)
					if (!ri->security_level && IsA(ri->clause, RowCompareExpr) && ROWCMP_KIND((const RowCompareExpr *) ri->clause) != ROWCMP_EQ)
						rs[kr++] = ri;
				return (sp4(c->p + 2, ps, rs, NULL, NULL), si4(c->i + 1, kp, kr, 0, 0), 0);
			}
			if (c->i[0] == 4)
			{
				si4(c->i + 1, list_length(((const RowCompareExpr *) ((const RestrictInfo *) c->p[3])->clause)->largs), ((const IndexPath *) c->p[2])->indexinfo->nkeycolumns, 0, 0);
				foreach_node(IndexClause, have, ((const IndexPath *) c->p[2])->indexclauses)
					if (have->rinfo == c->p[3])
						c->b[0] = true;
				return 0;
			}
			if (c->i[0] == 5)
			{
				RelOptInfo *r = c->p[1];
				const IndexPath *ip = c->p[2];
				const RowCompareExpr *rc = (const RowCompareExpr *) ((const RestrictInfo *) c->p[3])->clause;
				int			i = (int) c->i[1], st;
				const Node *lf = sift_strip_relabel_const(list_nth(rc->largs, i)), *rt = list_nth(rc->rargs, i);
				Oid			opno = list_nth_oid(rc->opnos, i), fam = ip->indexinfo->opfamily[i], lo, ro;
				return (su4(c->u, exprType(lf), exprType(rt), 0, 0), (IsA(lf, Var) && ((const Var *) lf)->varno == r->relid && !((const Var *) lf)->varlevelsup && ((const Var *) lf)->varattno == ip->indexinfo->indexkeys[i] && !contain_volatile_functions((Node *) rt) && !bms_is_member(r->relid, pull_varnos(c->p[0], (Node *) rt)) && get_op_opfamily_strategy(opno, fam) != 0) ? (get_op_opfamily_properties(opno, fam, false, &st, &lo, &ro), c->b[0] = OidIsValid(get_opfamily_proc(fam, lo, ro, 1)), 0) : 0);
			}
			if (c->i[0] == 6)
			{
				const IndexPath *ip = c->p[1];
				RowCompareExpr *irc = copyObject((RowCompareExpr *) ((RestrictInfo *) c->p[2])->clause);
				IndexClause *ic = makeNode(IndexClause);
				List	   *cols = NIL;
				irc->opfamilies = NIL;
				for (int k = 0; k < (int) c->i[1]; k++)
					cols = (irc->opfamilies = lappend_oid(irc->opfamilies, ip->indexinfo->opfamily[k]), lappend_int(cols, k));
				return (ic->rinfo = c->p[2], ic->indexquals = list_make1(make_simple_restrictinfo(c->p[0], (Expr *) irc)), ic->lossy = true, ic->indexcols = cols, c->p[3] = create_index_path(c->p[0], ip->indexinfo, lappend(list_copy(ip->indexclauses), ic), ip->indexorderbys, ip->indexorderbycols, ip->path.pathkeys, ip->indexscandir, ip->path.pathtype == T_IndexOnlyScan, NULL, 1.0, false), 0);
			}
			return c->i[0] == 7 ? (add_path(c->p[0], c->p[1]), 0) : 0;
		case 75:
			{
				PlannerInfo *root = c->p[0];
				IndexPath  *path = c->p[1];
				IndexOptInfo *index = ((int) c->i[0] <= 5 || (int) c->i[0] == 7) && (int) c->i[0] != 4 && path ? path->indexinfo : NULL;
				if (c->i[0] == 0)
				{
					Relation	irel = c->p[2] = index_open(index->indexoid, AccessShareLock);
					const SiftColRel *r = sift_col_plan_rel(irel);
					const SiftF2Rel *f = sift_f2_rel(irel);
					double	   *dv = c->p[4], ft = 1.0;
					int			nr = 0;
					for (int s = 0; s < SIFT_MANIFEST_TIME_COLS; s++)
						if (f->spec.time_cols[s] > 0)
							ft = Min(ft, cost_prefix_sel(root, path, r->schema, &(uint16) {(uint16) (f->spec.time_cols[s] - 1)}, 1));
					if (path->path.pathtype == T_IndexOnlyScan)
					{
						Bitmapset  *used = NULL;
						pull_varattnos((Node *) index->rel->reltarget->exprs, index->rel->relid, &used);
						foreach_node(RestrictInfo, ri, index->rel->baserestrictinfo)
							pull_varattnos((Node *) ri->clause, index->rel->relid, &used);
						for (int k = 0; k < index->ncolumns; k++)
							nr += index->indexkeys[k] && !cost_clauses_on(path, k) && bms_is_member(index->indexkeys[k] - FirstLowInvalidHeapAttributeNumber, used);
					}
					return (dv[0] = random_page_cost, dv[1] = cpu_operator_cost, dv[2] = cpu_index_tuple_cost, dv[3] = seq_page_cost, dv[4] = (double) index->pages, dv[5] = ft, dv[6] = sift_col_handed_sel(root, path, true), dv[7] = f->nkey > 0 ? cost_prefix_sel(root, path, r->schema, f->key_cols, f->nkey) : 1.0, dv[8] = index->rel->tuples, c->p[3] = root ? root->glob : NULL, si4(c->i + 1, index->ncolumns, f->nkey, f->nkey > 0 ? r->schema->cols[f->key_cols[0]].attno - 1 : -1, list_length(path->indexclauses)), c->i[5] = nr, sb4(c->b, path->path.pathtype == T_IndexOnlyScan, path->path.pathkeys != NIL, index->sortopfamily != NULL, f->epoch_kind != SIFT_EPOCH_NONE), su4(c->u, NBuffers, sift_limit(point_values, SIFT_POINT_MAX_VALUES), sift_limit(point_comp, SIFT_POINT_MAX_COMP), 0), 0);
				}
				if (c->i[0] == 2)
				{
					const RangeTblEntry *rte = planner_rt_fetch(index->rel->relid, root);
					HeapTuple	st = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(rte->relid), Int16GetDatum(index->indexkeys[0]), BoolGetDatum(rte->inh));
					double		lc = 0.0;
					AttStatsSlot sl;
					if (HeapTupleIsValid(st))
						(get_attstatsslot(&sl, st, STATISTIC_KIND_CORRELATION, get_opfamily_member(index->sortopfamily[0], index->opcintype[0], index->opcintype[0], BTLessStrategyNumber), ATTSTATSSLOT_NUMBERS) ? (lc = sl.nnumbers == 1 ? (index->reverse_sort[0] ? -sl.numbers[0] : sl.numbers[0]) : 0.0, free_attstatsslot(&sl), 0) : 0, ReleaseSysCache(st));
					return (c->u[0] = f64u(lc), 0);
				}
				if (c->i[0] == 3)
				{
					int			k = (int) c->i[1], nr, j = 0;
					List	   *l = cost_clauses_on(path, k);
					if ((nr = list_length(l)) > 0)
					{
						void	  **arr = palloc_array(void *, nr);
						foreach_node(RestrictInfo, ri, l)
							arr[j++] = ri;
						(c->p[2] = arr, c->i[2] = nr, su4(c->u, exprType((Node *) list_nth_node(TargetEntry, index->indextlist, k)->expr), index->opfamily[k], f64u(clauselist_selectivity(root, l, index->rel->relid, JOIN_INNER, NULL)), 0));
					}
					return 0;
				}
				if (c->i[0] == 4)
				{
					const Expr *cl = ((const RestrictInfo *) c->p[1])->clause;
					Oid			fam = (Oid) c->u[0];
					if (IsA(cl, ScalarArrayOpExpr))
					{
						const Node *arr = (const Node *) lsecond(((const ScalarArrayOpExpr *) cl)->args);
						bool		isc = IsA(arr, Const);
						return (sb4(c->b, get_op_opfamily_strategy(((const ScalarArrayOpExpr *) cl)->opno, fam) == BTEqualStrategyNumber, isc, ((const ScalarArrayOpExpr *) cl)->useOr, isc && !((const Const *) arr)->constisnull), c->p[2] = unconstify(Node *, arr), c->u[1] = isc ? sift_agg_const_array_len(arr) : 0, si4(c->i + 1, 3, estimate_array_length(root, (Node *) arr), 0, 0), 0);
					}
					return IsA(cl, NullTest) ? (c->i[1] = 1, 0) : IsA(cl, OpExpr) ? (c->b[0] = (c->i[1] = 2, get_op_opfamily_strategy(((const OpExpr *) cl)->opno, fam) == BTEqualStrategyNumber), 0) : 0;
				}
				if (c->i[0] == 5)
				{
					if (c->i[1] <= 1)
					{
						List	   *l = NIL;
						for (int j = 0; j < (int) c->i[2]; j++)
							l = lappend(l, ((void **) c->p[2])[j]);
						return (c->u[0] = f64u(c->i[1] == 0 ? sift_agg_in_lists_cost(index, l) : estimate_num_groups(root, l, Max(index->rel->tuples, 1.0), NULL, NULL)), 0);
					}
					{
						const SiftCardStatsView *vw = index->hypothetical ? NULL : sift_agg_rel_card_view(index->indexoid, false);
						const SiftColCardStats *cs = vw ? sift_card_col(vw, sift_f2_rel(c->p[2])->key_cols[0]) : NULL;
						return (c->b[0] = cs && (cs->flags & SIFT_CSTAT_HAS_RANGE)) ? (si4(c->i + 2, cs->min_i64, cs->max_i64, 0, 0), 0) : 0;
					}
				}
				if (c->i[0] == 6)
				{
					ArrayType  *at = DatumGetArrayTypeP(((const Const *) c->p[0])->constvalue);
					Oid			et = ARR_ELEMTYPE(at);
					c->u[0] = f64u((double) sift_agg_const_array_len((const Node *) c->p[0]));
					if (ord_key_type(et))
					{
						int16		el;
						bool		eb, *nulls;
						char		ea;
						Datum	   *elems;
						int			ne, cnt = 0;
						(get_typlenbyvalalign(et, &el, &eb, &ea), deconstruct_array(at, et, el, eb, ea, &elems, &nulls, &ne));
						if (ne <= (int) c->i[1])
						{
							for (int i = 0; i < ne; i++)
								if (!nulls[i])
									((int64 *) c->p[1])[cnt++] = et == INT2OID ? DatumGetInt16(elems[i]) : (et == INT4OID || et == DATEOID) ? DatumGetInt32(elems[i]) : DatumGetInt64(elems[i]);
							c->i[2] = (c->b[0] = true, cnt);
						}
						(pfree(elems), pfree(nulls));
					}
					return 0;
				}
				if (c->i[0] == 7)
				{
					const IndexClause *ic = list_nth_node(IndexClause, path->indexclauses, (int) c->i[1]);
					Node	   *expr = (Node *) list_nth_node(TargetEntry, index->indextlist, ic->indexcol)->expr;
					const Node *cl = (const Node *) ic->rinfo->clause;
					Oid			ec = exprCollation(expr);
					return (c->i[2] = ic->indexcol, c->b[0] = !OidIsValid(ec) || get_collation_isdeterministic(ec), c->p[2] = expr, su4(c->u, exprType(expr), (IsA(cl, OpExpr) && get_oprrest(((const OpExpr *) cl)->opno) == F_EQSEL) ? 1 : (IsA(cl, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) cl)->useOr && get_oprrest(((const ScalarArrayOpExpr *) cl)->opno) == F_EQSEL) ? sift_agg_const_array_len(lsecond(((const ScalarArrayOpExpr *) cl)->args)) : 0, 0, 0), 0);
				}
				return 0;
			}
		case 78: return (c->u[2] = f64u(index_pages_fetched(u64f(c->u[0]), Max(((IndexPath *) c->p[1])->indexinfo->pages, 1), u64f(c->u[1]), c->p[0])), 0);
		case 79: return (sift_phase_visit(sift_resource_id(core_cache_point, amcostestimate_visits, count)), 0);
		case 80:
			{
				int			nk = IndexRelationGetNumberOfKeyAttributes(rel);
				const SiftF2Rel *f;
				const SiftColRel *r;
				if (!sift_col_is_scope_journal(rel) && sift_col_ops(rel)->major == SIFT_FORMAT2_MAJOR && nk <= SIFT_BOUND_COMPS && !(r = sift_col_rel(rel))->stale && !r->nscope && (f = sift_f2_rel(rel))->nkey == nk)
				{
					for (int k = 0; k < nk; k++)
					{
						const SiftColDef *d = &r->schema->cols[f->key_cols[k]];
						((F2RsNativeOrderColC *) c->p[1])[k] = (F2RsNativeOrderColC) {d->attno, rel->rd_index->indkey.values[k], rel->rd_indoption[k], d->flags, (int32) f->kinds[f->key_cols[k]], d->type, d->lane, d->kind, f->spec.sort_flags[k], d->path[0] == '\0'};
					}
					c->i[0] = (c->b[0] = true, nk);
				}
				return 0;
			}
		case 81: return (su4(c->u, ((const SiftColDef *) c->p[0])->type, ((const SiftColDef *) c->p[0])->lane, ((const SiftColDef *) c->p[0])->kind, ((const SiftColDef *) c->p[0])->flags), c->b[0] = ((const SiftColDef *) c->p[0])->path[0] == '\0', 0);
		case 82:
			{
				const SiftColSample *s = c->p[1];
				TupleTableSlot *slot = MakeSingleTupleTableSlot(RelationGetDescr(rel), &TTSOpsHeapTuple);
				for (int i = 0; i < s->nrows; i++)
					(ExecStoreHeapTuple(s->rows[i].tuple, slot, false), ((SiftColSampleVisit) c->p[2])(slot, s->rows[i].range, c->p[3]));
				return (ExecDropSingleTupleTableSlot(slot), 0);
			}
		case 83:
			{
				ItemPointerData lo, hi;
				TableScanDesc scan;
				(ItemPointerSet(&lo, (BlockNumber) c->u[0], FirstOffsetNumber), ItemPointerSet(&hi, (BlockNumber) (c->u[0] + c->u[1] - 1), MaxOffsetNumber), scan = sift_table_beginscan_tidrange(rel, c->p[1], &lo, &hi));
				while (c->i[2] < c->i[1] && table_scan_getnextslot_tidrange(scan, ForwardScanDirection, c->p[2]))
					c->i[2] += ((SiftColSampleVisit) c->p[3])(c->p[2], (int) c->i[0], c->p[4]);
				return (table_endscan(scan), 0);
			}
		case 84: return c->b[0] ? (sp4(c->p + 1, RegisterSnapshot(GetTransactionSnapshot()), table_slot_create(rel, NULL), NULL, NULL), 0) : (c->p[2] ? (ExecDropSingleTupleTableSlot(c->p[2]), 0) : 0, c->p[1] ? (UnregisterSnapshot(c->p[1]), 0) : 0);
		/* check-memory: allow bounded by sample capacity */
		case 85: return (c->p[2] = palloc_array(SiftColSampleRow, ((SiftColSample *) c->p[1])->capacity), c->i[0] = 0, c->u[2] = 0, ((SiftColSample *) c->p[1])->nranges > 0 ? (c->u[1] = Max((Size) BLCKSZ, (Size) c->u[0] / ((SiftColSample *) c->p[1])->nranges), sift_col_sample_visit(rel, c->p[1], ord_copy_cb, c), 0) : 0, ((SiftColSample *) c->p[1])->rows = c->p[2], 0);
		case 86:
			{
				Relation	idx = c->p[1];
				const char *opt, *so;
				bool		pending = false;
				((!IsBinaryUpgrade && strcmp(sift_col_options_row_key(idx), "auto") == 0 && sift_col_track_deaf(rel)) ? (sift_col_set_option(idx, "track_changes", "off"), 0) : 0, sift_col_paths_redecide(idx) ? (sift_col_auto_paths(rel, idx, c->p[2]), 0) : 0);
				return ((*(opt = sift_col_options_key_order(idx)) == '\0' || (pending = sift_col_key_order_auto_pending(idx))) && (so = sift_f2_scope_key_order(idx, sift_col_rel(idx)))) ? (sift_col_set_option(idx, "key_order", psprintf("auto: %s", so)), c->b[1] = sift_col_rel(idx)->paths_pending, 0) : (c->b[0] = (*opt == '\0' || pending) && pending, c->b[1] = sift_col_rel(idx)->paths_pending, 0);
			}
		case 87:
			{
				Relation	idx = c->p[1];
				PAutoCandInfo *out = c->p[2];
				int			n = 0;
				for (int i = 0, natts = IndexRelationGetNumberOfKeyAttributes(idx); i < natts && n < (int) c->i[0]; i++)
				{
					Form_pg_attribute a = TupleDescAttr(RelationGetDescr(idx), i);
					AttrNumber	h = idx->rd_index->indkey.values[i];
					if (h && ord_key_type(a->atttypid) && !strchr(NameStr(a->attname), ','))
						(out[n] = (PAutoCandInfo) {h, ord_is_time(a->atttypid), sift_attr_is_fk(rel, h), sift_attr_is_unique(rel, h), ""}, strlcpy(out[n++].name, NameStr(a->attname), sizeof(out[0].name)));
				}
				return (c->i[1] = n, 0);
			}
		case 88:
			{
				const SiftColSample *s = c->p[1];
				const AttrNumber *hatts = c->p[2];
				TupleDesc	desc = RelationGetDescr(rel);
				int			nc = (int) c->i[0];
				for (uint32 r = 0; r < (uint32) c->u[0]; r++)
					for (int i = 0; i < nc; i++)
					{
						bool		isnull;
						Datum		d = heap_getattr(s->rows[(uint64) r * s->nrows / (uint32) c->u[0]].tuple, hatts[i], desc, &isnull);
						Oid			t = TupleDescAttr(desc, hatts[i] - 1)->atttypid;
						if (!(((bool *) c->p[4])[r * nc + i] = isnull))
							((int64 *) c->p[3])[r * nc + i] = t == INT2OID ? DatumGetInt16(d) : t == INT4OID ? DatumGetInt32(d) : t == DATEOID ? DatumGetDateADT(d) : DatumGetInt64(d);
					}
				return 0;
			}
		case 89: return (sift_col_set_option(c->p[1], "key_order", (c->p[2] = c->i[0] > 0 ? get_attname(RelationGetRelid(rel), (AttrNumber) c->i[0], false) : NULL, c->p[3] = c->i[1] > 0 ? get_attname(RelationGetRelid(rel), (AttrNumber) c->i[1], false) : NULL, c->p[2] && c->p[3] ? psprintf("auto: %s, %s", (const char *) c->p[2], (const char *) c->p[3]) : psprintf("auto: %s", c->p[2] ? (const char *) c->p[2] : c->p[3] ? (const char *) c->p[3] : ""))), 0);
		case 100: return (sift_xact_callback((trk_xact_cb_fn = c->p[0], trk_xact_hook), NULL), sift_subxact_callback((trk_subxact_cb_fn = c->p[1], trk_subxact_hook), NULL), 0);
		case 101:
			if (c->b[0] && !(c->b[0] = sift_col_track_on(rel)))
				return 0;
			return (c->b[0] ? (sift_xact_touch(), 0) : 0, su4(c->u, rel->rd_locator.spcOid, rel->rd_locator.dbOid, rel->rd_locator.relNumber, sift_f2_tid(c->p[1])), c->u[4] = c->b[0] ? GetCurrentSubTransactionId() : GetCurrentCommandId(false), c->u[5] = c->b[0] ? GetCurrentCommandId(false) : 0, c->i[0] = work_mem, 0);
		case 102: return c->i[0] == 0 ? (su4(c->u, RelationGetRelid(rel), RelationGetRelid((Relation) c->p[1]), sift_catmemo_begin(&trk_memo_ring), 0), 0) : (c->b[0] = sift_catmemo_valid(&trk_memo_ring, c->u[0]), 0);
		case 103:
			if (c->i[0] == 0)
			{
				TriggerData *td = (TriggerData *) ((FunctionCallInfo) c->p[0])->context;
				if ((c->b[0] = TRIGGER_FIRED_FOR_ROW(td->tg_event)))
				{
					SiftColTrackEntry *e = sift_col_track_entry(td->tg_trigger->tgoid);
					(sp4(c->p + 1, td, e, td->tg_relation, td->tg_trigtuple), sp4(c->p + 4, td->tg_trigtuple, td->tg_newtuple, e->cx, e->state), su4(c->u, e->index, e->generation, GetCurrentCommandId(false), sift_stage_epoch()), c->u[4] = td->tg_trigger->tgoid, sb4(c->b, true, TRIGGER_FIRED_BY_UPDATE(td->tg_event), F2R_NO_TRK, F2R_MUTED(e)));
				}
				return 0;
			}
			if (c->i[0] == 1)
			{
				Relation	idx = c->p[1];
				const SiftF2Rel *f = sift_f2_rel(idx);
				/* check-memory: allow no lock or catalog read before last use */
				const SiftColRel *r = sift_col_rel(idx);
				AttrNumber *ia = c->p[3], *ha = c->p[4], ja = InvalidAttrNumber;
				bool		dir = RelationGetIndexPredicate(idx) == NIL;
				(c->u[0] = RelationGetRelid(idx), c->p[5] = unconstify(SiftPartSpec *, &f->spec), c->p[6] = MemoryContextAllocZero(c->p[0], f->ncols * sizeof(SiftCell)), sift_f2_journal_on(idx) ? ((void) sift_f2_journal_key(c->p[2], idx, &ja), 0) : 0);
				for (int k = 0; k < f->nkey; k++)
					dir &= (ha[k] = idx->rd_index->indkey.values[(ia[k] = r->schema->cols[f->key_cols[k]].attno) - 1]) != InvalidAttrNumber;
				return (sb4(c->b, dir, dir && RelationGetIndexExpressions(idx) == NIL, false, false), c->i[1] = ja, 0);
			}
			if (c->i[0] == 2)
			{
				MemoryContext old = MemoryContextSwitchTo(c->p[0]);
				IndexInfo  *info = BuildIndexInfo(c->p[1]);
				EState	   *es = CreateExecutorState();
				return (sp4(c->p + 3, info, es, MakeSingleTupleTableSlot(CreateTupleDescCopy(RelationGetDescr((Relation) c->p[2])), &TTSOpsHeapTuple), info->ii_Predicate != NIL ? ExecPrepareQual(info->ii_Predicate, es) : NULL), MemoryContextSwitchTo(old), 0);
			}
			if (c->i[0] == 3)
				return (c->b[1] = trk_extract_leaf(c->p[2], ((TriggerData *) c->p[0])->tg_relation, c->b[3] ? ((TriggerData *) c->p[0])->tg_newtuple : ((TriggerData *) c->p[0])->tg_trigtuple, c->p[1], c->p[3], c->b[0], (const AttrNumber *) (uintptr_t) c->i[2], (const AttrNumber *) (uintptr_t) c->i[3], c->p[5], c->p[6], c->p[7], (ExprState *) (uintptr_t) c->i[1], c->p[4], (SiftL0Bounds *) (uintptr_t) c->u[0]), c->b[2] = c->u[0] && ((SiftL0Bounds *) (uintptr_t) c->u[0])->flags != 0, 0);
			if (c->i[0] == 7)
			{
				MemoryContext rcx = c->b[0] ? AllocSetContextCreate(CurrentMemoryContext, "sift_col track recursive", ALLOCSET_SMALL_SIZES) : ((SiftColTrackEntry *) c->p[0])->cx;
				return c->b[0] ? (sp4(c->p, CurrentMemoryContext, rcx, MemoryContextAllocZero(rcx, sizeof(SiftChainRoots)), NULL), 0) : (((SiftColTrackEntry *) c->p[0])->state = NULL, ((SiftColTrackEntry *) c->p[0])->release = NULL, MemoryContextReset(rcx), c->p[2] = MemoryContextAllocZero(rcx, sizeof(SiftChainRoots)), 0);
			}
			if (c->i[0] == 9 || c->i[0] == 10)
			{
				Oid			cand = (Oid) c->u[0];
				if (c->i[0] == 9)
					return (!OidIsValid(cand) ? (sift_col_track_orphan_fired(), 0) : 0, (c->b[0] = OidIsValid(cand) && sift_col_track_index_live(cand)) ? (c->p[2] = index_open(cand, RowExclusiveLock), c->b[1] = ((Relation) c->p[2])->rd_index->indisready && !sift_quarantine_skips(c->p[2], SIFT_SKIP_WRITE) && sift_col_ops(c->p[2])->tracks_addresses, 0) : 0);
				{
					Relation	cr = !get_index_isvalid(cand) && get_rel_relam(cand) == sift_catalog()->col_am && sift_col_track_index_live(cand) ? try_relation_open(cand, RowExclusiveLock) : NULL;
					return (c->p[0] = cr) ? (sb4(c->b, cr->rd_index->indislive && cr->rd_index->indisready && !cr->rd_index->indisvalid, sift_quarantine_skips(cr, SIFT_SKIP_WRITE), false, false), 0) : 0;
				}
			}
			if (c->i[0] == 13)
			{
				TriggerData *td = c->p[0];
				if (!(c->b[0] = TRIGGER_FIRED_BY_UPDATE(td->tg_event) && HeapTupleHeaderIsHeapOnly(td->tg_newtuple->t_data)))
				{
					ItemPointerData tid = td->tg_trigtuple->t_self;
					if (HeapTupleHeaderIsHeapOnly(td->tg_trigtuple->t_data) && !F2R_NO_ROOT)
						ItemPointerSetOffsetNumber(&tid, sift_chain_root(c->p[1], td->tg_relation, &tid));
					su4(c->u, ((uint64) tid.ip_blkid.bi_lo << 16) | tid.ip_blkid.bi_hi, tid.ip_posid, 0, 0);
				}
				return 0;
			}
			if (c->i[0] == 14)
				return (c->p[3] = index_open((Oid) c->u[0], NoLock), c->p[4] = &sift_f2_rel(c->p[3])->spec, c->p[5] = ((TriggerData *) c->p[0])->tg_newtuple ? &((TriggerData *) c->p[0])->tg_newtuple->t_self : NULL, su4(c->u, c->u[0], sift_f2_tid(c->p[2]), ((TriggerData *) c->p[0])->tg_newtuple ? sift_f2_tid(&((TriggerData *) c->p[0])->tg_newtuple->t_self) : 0, HeapTupleHeaderGetCmax(((TriggerData *) c->p[0])->tg_trigtuple->t_data)), 0);
			if (c->i[0] == 16)
				return (c->b[3] = sift_cdi_stage_update(c->b[0], &(SiftF2DiffEnv) {.heap = ((TriggerData *) c->p[0])->tg_relation, .index = c->p[1], .f = sift_f2_rel(c->p[1]), .range = c->p[3], .direct = c->b[1], .info = c->p[5], .estate = c->p[6], .slot = c->p[7], .pred = (ExprState *) (uintptr_t) c->i[1], .cx = c->p[4]}, c->p[2], ((TriggerData *) c->p[0])->tg_trigtuple, ((TriggerData *) c->p[0])->tg_newtuple, c->u[0], c->b[2]), 0);
			return c->i[0] == 4 ? (c->p[0] ? (ExecDropSingleTupleTableSlot(c->p[0]), 0) : 0, c->p[1] ? (FreeExecutorState(c->p[1]), 0) : 0) : c->i[0] == 5 ? (MemoryContextSwitchTo(c->p[0]), MemoryContextDelete(c->p[1]), 0) : c->i[0] == 6 ? (c->b[0] ? (c->p[0] = index_open((Oid) c->u[0], RowExclusiveLock), 0) : (index_close(rel, NoLock), c->b[1] ? (F2R_MUTE(c->p[1]), 0) : 0)) : c->i[0] == 8 ? (((SiftColTrackEntry *) c->p[0])->state = c->p[1], ((SiftColTrackEntry *) c->p[0])->release = c->p[2], 0) : c->i[0] == 11 ? (relation_close(rel, c->b[0] ? NoLock : RowExclusiveLock), 0) : c->i[0] == 12 ? (c->b[0] ? (c->p[2] = sift_mem_allocset_create(c->p[0], "sift_col track diff")) : NULL, index_close(c->p[1], NoLock), 0) : c->i[0] == 15 ? (c->b[0] ? (sift_cdi_flush_remapped_delete(rel, c->p[2], c->u[0]), c->u[1] = GetCurrentTransactionId(), c->u[2] = GetCurrentSubTransactionId(), 0) : (index_close(rel, NoLock), 0)) : c->i[0] == 17 ? (c->p[0] ? (ExecClearTuple(c->p[0]), 0) : 0, MemoryContextReset(c->p[1]), 0) : 0;
		case 104:
			{
				Relation	idx = c->p[1];
				if (c->i[0] == 0)
				{
					Hear		h[2];
					return (sift_col_hear_read(RelationGetRelid(rel), idx, sift_col_hear_find(idx, true), h), sb4(c->b, h[0].ok && h[1].ok && h[0].witness == h[1].witness, sift_col_track_deaf(rel) != NULL, sift_col_track_on(idx), false), su4(c->u, h[0].witness, (h[0].frozen && h[1].frozen) ? FrozenTransactionId : h[0].witness, 0, 0), 0);
				}
				if (c->i[0] == 1)
				{
					SiftSwapOrigin orig;
					bool		want = !c->b[3] || c->b[2];
					if (c->b[3])
						(F2R_HOLD(sift_test_col_track_gate), sift_col_track_check(rel, idx));
					return (want && (c->b[0] = sift_col_swap_origin_evidence(rel, idx, true, &orig))) ? (sb4(c->b, true, orig.in_service, orig.h[0].ok && orig.h[1].ok, orig.ric), su4(c->u, orig.h[0].witness, orig.h[1].witness, orig.first_trigger, (orig.whole ? 1 : 0) | (orig.tracks_addresses ? 2 : 0)), 0) : 0;
				}
				if (c->i[0] == 2)
				{
					HearPlan	plan = sift_col_hear_plan(rel, idx, sift_col_hear_find(idx, true));
					if (!c->b[1])
						return (c->i[1] = (plan.bad || sift_col_hear_plan_empty(&plan)) ? SIFT_MSTEP_DONE : (!ConditionalLockRelationOid(RelationGetRelid(rel), ShareRowExclusiveLock) || !sift_col_hear_apply(rel, idx, &plan)) ? SIFT_MSTEP_BUSY : (CommandCounterIncrement(), SIFT_MSTEP_MORE), 0);
					if (plan.bad || !sift_col_hear_plan_empty(&plan))
					{
						bool		may = sift_col_hear_may_make(rel, idx, c->b[0]);
						F2R_HOLD(sift_test_col_track_decided_gate);
						if (!may)
							ereport(NOTICE, (errmsg("sift_col index \"%s\": its track_changes triggers were not made, so deletes are checked in the heap", sift_col_final_name(idx)), errdetail("Another statement holds the table, or a table above it, and a REINDEX does not wait for it."), errhint("ALTER INDEX %s SET (track_changes = 'off'), then SET (track_changes = %s)", sift_col_index_ref(idx), quote_literal_cstr(sift_col_options_row_key(idx)))));
						else if (plan.bad)
							(sift_col_hear_drop_all(idx), sift_col_hear_create(rel, idx), CommandCounterIncrement());
						else if (!sift_col_hear_apply(rel, idx, &plan))
							c->b[3] = true;
						else
							CommandCounterIncrement();
					}
					return 0;
				}
				if (c->i[0] == 3 && c->i[1] == 1)
				{
					Relation	h = sift_col_open_heap_briefly(idx, AccessExclusiveLock, "change its track_changes triggers");
					return (sift_col_hear_remove(idx), table_close(h, NoLock), 0);
				}
				return c->i[1] == 0 ? (sb4(c->b, RelationGetNumberOfBlocks(idx) != 0, sift_col_track_on(idx), sift_col_hear_find(idx, false) != NIL, false), 0) : c->i[1] == 2 ? (c->p[2] = sift_col_open_heap_briefly(idx, ShareRowExclusiveLock, "change its track_changes triggers"), 0) : (table_close(rel, NoLock), 0);
			}
		case 105:
			if (c->i[0] == 0)
			{
				bool		b0 = rel->rd_rel->relkind == RELKIND_INDEX && sift_col_track_on(rel) && rel->rd_index->indisready, b1 = b0 && sift_xid_unassignable(), b2 = b0 && !b1 && rel->rd_index->indisvalid, b3 = false;
				Oid			ids[2] = {RelationGetRelid(rel), rel->rd_index->indrelid};
				for (int k = 0; b0 && !b1 && !b2 && k < 2 && !b3; k++)
					if (OidIsValid(ids[k]))
					{
						LOCKTAG		tag;
						int			nh = 0;
						VirtualTransactionId *v;
						(SET_LOCKTAG_RELATION(tag, MyDatabaseId, ids[k]), (v = GetLockConflicts(&tag, ShareUpdateExclusiveLock, &nh)) ? (pfree(v), 0) : 0, b3 = nh > 0);
					}
				return (sb4(c->b, b0, b1, b2, b3), c->i[1] = GetCurrentTimestamp(), b2 ? (c->p[2] = try_table_open(rel->rd_index->indrelid, NoLock), 0) : 0);
			}
			return c->i[0] == 1 ? (su4(c->u, GetOldestNonRemovableTransactionId(c->p[1]), U64FromFullTransactionId(ReadNextFullTransactionId()), 0, 0), 0) : c->i[0] == 2 ? (c->i[1] == 0 ? ((void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, FullTransactionIdFromU64(c->u[0])), 0) : (CacheInvalidateRelcache(c->p[1]), 0)) : c->i[0] == 3 ? (sb4(c->b, IsolationIsSerializable(), c->p[2] && ((Snapshot) c->p[2])->snapshot_type == SNAPSHOT_MVCC, sift_maint_workers_disabled(), false), 0) : c->i[0] == 4 ? (c->b[0] = (TransactionId) c->u[1] == FrozenTransactionId || GlobalVisCheckRemovableXid(c->p[1], (TransactionId) c->u[1]), 0) : c->i[0] == 5 ? (c->b[0] ? ((void) sift_maint_enqueue_here(&(SiftMaintReq) {.db = MyDatabaseId, .rel = RelationGetRelid(rel), .kind = SIFT_MK_TRACK_SEAL, .tier = SIFT_MAINT_TIER_DEFAULT}), 0) : (c->b[1] = sift_async_maintenance && IsUnderPostmaster && !IsParallelWorker() && !RecoveryInProgress() && rel->rd_rel->relpersistence != RELPERSISTENCE_TEMP && rel->rd_index->indisvalid && sift_maint_options(rel)->enabled && sift_col_track_on(rel) && sift_maint_here_available() && !sift_col_track_deaf(c->p[1])) ? (c->u[0] = RelationGetRelid(rel), si4(c->i + 1, GetCurrentTimestamp(), (int64) sift_maintenance_naptime * 1000, 0, 0), 0) : 0) : c->i[0] == 6 ? (c->b[0] = (c->p[1] = table_open(rel->rd_index->indrelid, AccessShareLock), rel->rd_index->indisvalid), 0) : c->i[0] == 7 ? (table_close(rel, AccessShareLock), 0) : c->i[0] == 8 ? (sb4(c->b, rel->rd_index->indisvalid, TransactionIdIsNormal((TransactionId) c->u[1]) && !XactReadOnly && !RecoveryInProgress() && !IsParallelWorker() && !IsInParallelMode(), sift_index_out(rel, ((uint32) c->u[0] & SIFT_META_FLAG_QUARANTINED) ? SIFT_META_QUARANTINED : 0), (TransactionId) c->u[1] == FrozenTransactionId || (TransactionIdIsNormal((TransactionId) c->u[1]) && (TransactionIdPrecedes((TransactionId) c->u[1], ((Snapshot) c->p[2])->xmin) || (!XidInMVCCSnapshot((TransactionId) c->u[1], c->p[2]) && TransactionIdDidCommit((TransactionId) c->u[1]))))), c->i[1] = AfterTriggerPendingOnRel(RelationGetRelid((Relation) c->p[1])), 0) : 0;
		default: return 0;
	}
}

SiftStatus
f2r_host_call(int32 op, F2rCall *c, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st)
	{
		(void) f2r_exec(op, c);
	}
	SIFT_HOST_CATCH();
	if (op == 103 && c->i[0] == 14 && st == SIFT_STATUS_OK)
		sift_errctx_push(c->p[1], (Oid) c->u[0]);
	else if (op == 103 && c->i[0] == 15 && !c->b[0] && c->p[1] != NULL)
		sift_errctx_pop(c->p[1]);
	return st;
}
