/*
 * src/host_pg/f1_pg_index_scan.c - PostgreSQL leaves and
 * callback trampolines, and globals for Format 1 AM scan, build, btree, and choices.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include <sys/statvfs.h>
#include "access/nbtree.h"
#include "access/relscan.h"
#include "catalog/indexing.h"
#include "catalog/pg_am.h"
#include "catalog/pg_operator_d.h"
#include "commands/progress.h"
#include "commands/tablespace.h"
#include "common/pg_prng.h"
#include "executor/instrument.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "parser/parsetree.h"
#include "pgstat.h"
#include "storage/read_stream.h"
#include "utils/datum.h"
#include "utils/guc.h"
#include "utils/selfuncs.h"
#include "utils/tuplesort.h"
#include "agg/engine.h"
#include "col/am/ffi.h"
#include "col/f1/ffi.h"
#include "col/f1/conn/conn.h"
#include "core/bounds.h"
#include "postgres.h"
#include "utils/backend_progress.h"
#include "utils/rel.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
#include "core/test_phase.h"

static inline void
sift_cbatch_add_scoped(SiftColBatch *dst, const SiftColBatch *src, uint32 r, int scope_leaf, int64 scope_key, const bool *kept)
{
	SiftColRowRef ref = {src, r};

	sift_cbatch_add_scoped_rows(dst, &ref, sizeof(ref), 1, scope_leaf, scope_key, kept);
}

static inline void
sift_seg_set_xstamp(SiftSegEntry *e, SiftXStamp s)
{
	if (e->flags & SIFT_SEG_XPENDING)
		e->pad = 0;
	if (e->flags & (SIFT_SEG_XSTAMP | SIFT_SEG_XPENDING))
		e->reserved = e->sum_dl = 0;
	e->flags &= ~(SIFT_SEG_XSTAMP | SIFT_SEG_XPENDING);
	if (!TransactionIdIsNormal(s.next))
		return;
	e->reserved = s.next;
	if (s.open == 0)
		e->flags |= SIFT_SEG_XSTAMP;
	else
	{
		Assert(!(e->flags & SIFT_SEG_SCOPE));
		e->flags |= SIFT_SEG_XPENDING;
		e->pad = s.base;
		e->sum_dl = s.open;
	}
}


static inline bool
sift_build_heap_total(Relation heap)
{
	if (heap->rd_rel->reltuples <= 0)
		return false;
	pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_TOTAL, (int64) heap->rd_rel->reltuples);
	return true;
}

bool		sift_enable_col_scan = true;
#ifdef SIFT_TESTING
int64		sift_col_key_sorts;
bool		sift_test_no_log_hide = false;
uint64		sift_test_col_log_hidden_count = 0;
#endif
typedef struct F1A1Publish
{
	SiftSegEntry *segs;
	int			nsegs;
} F1A1Publish;
extern uint64 sift_rs_f1a1_cb(uint32 id, void *a, void *b, void *c, void *d, uint64 u);
extern SiftStatus sift_rs_f1a1_cb_try(uint32 id, void *a, void *b, void *c, void *d, uint64 u, uint64 *out, SiftErrBuf *err);
extern void sift_rs_ordm_release(void *arg);
static set_rel_pathlist_hook_type prev_pathlist_hook;
static ColScanAcc *f1a1_scan_acc;
static uint64
f1a1_cb_call(uint32 id, void *a, void *b, void *c, void *d, uint64 u)
{
	uint64		out = 0;
	SIFT_RS_CALL(NULL, sift_rs_f1a1_cb_try(id, a, b, c, d, u, &out, &_sift_eb));
	return out;
}
static uint64 f1a1_gbuf_oldest(void *c pg_attribute_unused()) { return sift_rs_f1a1_cb(0, NULL, NULL, NULL, NULL, 0); }
static void f1a1_adjust_indexes(PlannerInfo *root, Oid relid pg_attribute_unused(), RelOptInfo *rel) { (void) f1a1_cb_call(1, root, rel, NULL, NULL, 0); }
static void f1a1_build_cb(Relation idx pg_attribute_unused(), ItemPointer tid, Datum *v, bool *isn, bool alive, void *st) { (void) f1a1_cb_call(3, st, tid, v, isn, alive ? 1 : 0); }
static void f1a1_price_cb(Relation idx pg_attribute_unused(), ItemPointer tid, Datum *v, bool *isn, bool alive, void *st) { (void) f1a1_cb_call(4, st, tid, v, isn, alive ? 1 : 0); }
static void f1a1_sample_cb(Relation idx pg_attribute_unused(), ItemPointer tid, Datum *v, bool *isn, bool alive, void *st) { (void) f1a1_cb_call(5, st, tid, v, isn, alive ? 1 : 0); }
static BlockNumber f1a1_probe_next(ReadStream *s pg_attribute_unused(), void *d, void *pb) { return (BlockNumber) sift_rs_f1a1_cb(6, d, pb, NULL, NULL, 0); }
static BlockNumber f1a1_feed_next(ReadStream *s pg_attribute_unused(), void *d, void *pb) { return (BlockNumber) f1a1_cb_call(7, d, pb, NULL, NULL, 0); }
static bool
f1a1_gbuf_evict(void *c pg_attribute_unused())
{
	void	   *p = (void *) (uintptr_t) sift_rs_f1a1_cb(2, NULL, NULL, NULL, NULL, 0);
	if (p == NULL)
		return false;
	sift_cache_free(p);
	return true;
}
static void
f1a1_set_rel_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (prev_pathlist_hook)
		prev_pathlist_hook(root, rel, rti, rte);
	if (sift_enable_col_scan)
		(void) f1a1_cb_call(13, root, rel, NULL, NULL, 0);
}
static void
f1a1_scan_add(int leaf, int kind, const SiftCcScanSum *chosen, const SiftCcScanSum *kept)
{
	if (leaf >= SIFT_COL_SCAN_LEAVES)
		return;
	SpinLockAcquire(&f1a1_scan_acc->mutex);
	for (int i = 0; i < 2; i++)
	{
		SiftCcScanSum *to = &f1a1_scan_acc->sum[kind][leaf][i];
		const SiftCcScanSum *fr = i == 0 ? chosen : kept;
		to->n += fr->n;
		to->raw += fr->raw;
		to->z += fr->z;
		to->l += fr->l;
	}
	SpinLockRelease(&f1a1_scan_acc->mutex);
}
static void
f1a1_publish_cb(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra pg_attribute_unused(), void *arg)
{
	F1A1Publish *p = arg;
	memcpy(dir->segs, p->segs, p->nsegs * sizeof(SiftSegEntry));
	dir->nsegs = p->nsegs;
	for (int i = 0; i < p->nsegs; i++)
	{
		meta->ndocs += (p->segs[i].flags & SIFT_SEG_SCOPE) ? 0 : p->segs[i].ndocs;
		meta->next_gen = Max(meta->next_gen, p->segs[i].gen + 1);
	}
}
static bool
f1a1_exec_param_of_parent(Node *n, PlannerInfo *root)
{
	if (n == NULL)
		return false;
	if (IsA(n, Param) && ((Param *) n)->paramkind == PARAM_EXEC)
	{
		for (PlannerInfo *up = root->parent_root; up != NULL; up = up->parent_root)
		{
			foreach_node(PlannerParamItem, ppi, up->plan_params)
			{
				if (ppi->paramId == ((Param *) n)->paramid)
					return true;
			}
		}
		return false;
	}
	return expression_tree_walker(n, f1a1_exec_param_of_parent, root);
}
SIFT_REL_INFO_HOOK(col_scan, f1a1_adjust_indexes)
static const SiftCacheKind f1a1_gbuf_kind = {"agg_cursors", f1a1_gbuf_oldest, f1a1_gbuf_evict, NULL};
void sift_pg_f1_scan_cache_register(void) { sift_cache_register(&f1a1_gbuf_kind); }
void sift_pg_f1_col_scan_install(void) {
	col_scan_install();
	prev_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = f1a1_set_rel_pathlist;
}
void sift_pg_f1_scan_phase_visit(void) { sift_phase_visit(sift_resource_id(col_ordered_spill, ord_spill_visits, count)); }
void sift_pg_f1_memory_context_register_reset_callback(void *ptr, void *cxt) {
	SiftOrdMerge *g = ptr;
	g->release.func = sift_rs_ordm_release;
	g->release.arg = g;
	MemoryContextRegisterResetCallback(cxt, &g->release);
}
SiftStatus sift_pg_f1_col_am_oid(uint64 *out_value, double *out_value2, double *out_value3, double *out_value4, double *out_value5, bool *out_flag, bool *out_flag2, uint32 *out_value6, SiftErrBuf *err) {
	CF_TRY(err, *out_value = (uint64) work_mem;
	*out_value2 = seq_page_cost;
	*out_value3 = cpu_tuple_cost;
	*out_value4 = cpu_index_tuple_cost;
	*out_value5 = cpu_operator_cost;
	*out_flag = sift_enable_col_scan;
	*out_flag2 = sift_enable_agg;
	*out_value6 = sift_col_am_oid());
}
void sift_pg_f1_no_skip(bool *out_flag) {
	*out_flag = false;
#ifdef SIFT_TESTING
	((void) (*out_flag = sift_test_col_gorder_noskip));
#endif
}
void sift_pg_f1_count_dead(uint64 value, bool *out_flag) {
	*out_flag = false;
#ifdef SIFT_TESTING
	((void) (sift_col_gdead_stat[2] += value));
#endif
}
void sift_pg_f1_no_hide(bool *out_flag) {
	*out_flag = false;
#ifdef SIFT_TESTING
	((void) (*out_flag = sift_test_no_log_hide));
#endif
}
void sift_pg_f1_count_hidden(bool *out_flag) {
	*out_flag = false;
#ifdef SIFT_TESTING
	((void) (++sift_test_col_log_hidden_count));
#endif
}
void sift_pg_f1_count_sorts(bool *out_flag) {
	*out_flag = false;
#ifdef SIFT_TESTING
	((void) (++sift_col_key_sorts));
#endif
}
SiftStatus sift_pg_f1_invalidate(void *idx, bool *out_flag, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		*out_flag = false;
#ifdef SIFT_TESTING
		(sift_col_test_inval(idx));
#endif
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_pg_f1_wait_phase(int32 phase, bool *out_flag, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		*out_flag = false;
#ifdef SIFT_TESTING
		SIFT_TEST_GATE(sift_test_build_gate && phase == SIFT_TEST_PHASE_COL_BUILD_WRITE, 8);
		sift_test_phase_wait_id(phase);
#endif
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_pg_f1_scan_begin(void *ptr, int32 nkeys, int32 norderbys, void **out_ptr2, SiftErrBuf *err) {
	CF_TRY(err, IndexScanDesc sc = ptr;
	{
		Relation	idx = ptr;
		ColScanOpaque *so = palloc0(sizeof(ColScanOpaque));
		sc = RelationGetIndexScan(idx, nkeys, norderbys);
		so->hdr.ops = &sift_col_f1_ops;
		so->cxt = AllocSetContextCreate(CurrentMemoryContext, "sift_col scan", ALLOCSET_DEFAULT_SIZES);
		so->scx = AllocSetContextCreate(CurrentMemoryContext, "sift_col scan source", ALLOCSET_DEFAULT_SIZES);
		so->batch = AllocSetContextCreate(so->cxt, "sift_col scan batch", ALLOCSET_DEFAULT_SIZES);
		sc->opaque = so;
		sc->xs_itupdesc = RelationGetDescr(idx);
		so->project = sift_col_ioss_take(idx, &so->ordered, &so->ordpair, &so->want);
		*out_ptr2 = sc;
	});
}
void sift_pg_f1_scan_fields(void *scan, void **out_ptr, void **out_ptr2, void **out_ptr3, void **out_ptr4, void **out_ptr5, int32 *out_num, bool *out_flag, bool *out_flag2) {
	IndexScanDesc sc = scan;
	{
		*out_ptr = sc->opaque;
		*out_ptr2 = sc->indexRelation;
		*out_ptr3 = sc->xs_snapshot;
		*out_ptr4 = sc->xs_itupdesc;
		*out_ptr5 = sc->keyData;
		*out_num = sc->numberOfKeys;
		*out_flag = sc->xs_want_itup;
		*out_flag2 = sc->xs_snapshot != NULL && sc->xs_snapshot->snapshot_type == SNAPSHOT_MVCC;
	}
}
void sift_pg_f1_scan_keys(void *scan, void *keys) {
	IndexScanDesc sc = scan;
	if (keys && sc->numberOfKeys > 0)
	memcpy(sc->keyData, keys, sc->numberOfKeys * sizeof(ScanKeyData));
}
void sift_pg_f1_scan_tuple(void *scan, uint32 blk, uint32 tid, bool flag, bool want_itup, void *itup_ptr) {
	IndexScanDesc sc = scan;
	{
		ItemPointerSet(&sc->xs_heaptid, blk, (OffsetNumber) tid);
		sc->xs_recheck = flag;
		if (want_itup)
		{
			((IndexTuple) itup_ptr)->t_tid = sc->xs_heaptid;
			sc->xs_itup = itup_ptr;
		}
	}
}
SiftStatus sift_pg_f1_index_form_tuple(void *desc, void *vals, void *nulls, void **out_ptr, uint64 *out_value, uint64 *out_value2, SiftErrBuf *err) {
	CF_TRY(err, IndexTuple	t = index_form_tuple(desc, vals, nulls);
	*out_ptr = t;
	*out_value = (uint64) IndexInfoFindDataOffset(t->t_info);
	*out_value2 = (uint64) IndexTupleSize(t));
}
void sift_pg_f1_att_align_nominal(void *desc, int32 att_idx, uint64 align_off, uint32 *out_value, int32 *out_num, bool *out_flag, uint64 *out_value2) {
	Form_pg_attribute a = TupleDescAttr((TupleDesc) desc, att_idx);
	*out_value = a->atttypid;
	*out_num = a->attlen;
	*out_flag = a->attbyval;
	*out_value2 = (uint64) att_align_nominal((Size) align_off, a->attalign);
}
void sift_pg_f1_sk_argument(void *scan, int32 num, int32 *out_num2, int32 *out_num3, int32 *out_num4, uint64 *out_value) {
	const ScanKeyData *sk = &((IndexScanDesc) scan)->keyData[num];
	*out_num2 = sk->sk_attno;
	*out_num3 = sk->sk_strategy;
	*out_num4 = sk->sk_flags;
	*out_value = (uint64) sk->sk_argument;
}
SiftStatus sift_pg_f1_scan_preds(void *ptr, int32 ncols, void *ptr2, void *idx, void *scan, void *ptr3, bool *out_flag, bool *out_flag2, SiftErrBuf *err) {
	CF_TRY(err, ColKeys		ck = {.defs = ptr, .ndefs = ncols, .first = ptr2, .idesc = RelationGetDescr((Relation) idx)};
	*out_flag = scan_preds(scan, &ck, ptr3);
	*out_flag2 = ck.recheck);
}
SiftStatus sift_pg_f1_tbm_add_tuples(void *tbm, void *tids, int32 ntids, bool recheck, SiftErrBuf *err) { CF_TRY(err, (tbm_add_tuples(tbm, tids, ntids, recheck))); }
SiftStatus sift_pg_f1_pgstat_count_index_scan(void *idx, void *ptr, void *scan, SiftErrBuf *err) {
	CF_TRY(err, pgstat_count_index_scan((Relation) idx);
	sift_col_scan_note(idx, ptr);
	sift_count_search((IndexScanDesc) scan));
}
SiftStatus sift_pg_f1_int_key(uint32 ki, uint64 rg, int64 *out_num, SiftErrBuf *err) { CF_TRY(err, ((void) (*out_num = sift_int_key(ki, (Datum) rg)))); }
SiftStatus sift_pg_f1_f4_datum(uint64 rg, bool flag, double value, bool flag2, void *rt, uint32 slen, bool byval, int32 attlen, uint64 *out_rg, SiftErrBuf *err) {
	CF_TRY(err, *out_rg = rg;
	((void) (*out_rg = flag ? (uint64) sift_f4_datum(value) : flag2 ? (uint64) PointerGetDatum(cstring_to_text_with_len(rt, slen)) : (uint64) datumCopy((Datum) *out_rg, byval, (int16) attlen))));
}
SiftStatus sift_pg_f1_col_begin(void *ptr, void *ptr2, int32 num, SiftErrBuf *err) { CF_TRY(err, (sift_col_begin(ptr, ptr2, num, 0, PG_UINT32_MAX))); }
SiftStatus sift_pg_f1_tomb_verdict(void *snap, void *ptr, int32 *out_num, SiftErrBuf *err) { CF_TRY(err, ((void) (*out_num = (int32) sift_tomb_verdict(snap, ptr)))); }
SiftStatus sift_pg_f1_ord_sort_create(bool desc, bool pair, void *cxt, uint64 mem_kb, void **out_ptr, void **out_ptr2, void **out_ptr3, SiftErrBuf *err) {
	CF_TRY(err, TupleDesc	td = CreateTemplateTupleDesc(3);
	AttrNumber	att[3] = {1, 2, 3};
	Oid			opid = desc ? 413 : Int8LessOperator;
	Oid			ops[3] = {opid, opid, opid};
	Oid			coll[3] = {InvalidOid, InvalidOid, InvalidOid};
	bool		nf[3] = {desc, desc, desc};
	int			sk = pair ? 0 : 1;
	MemoryContext old = MemoryContextSwitchTo(cxt);
	for (int i = 1; i <= 3; i++)
	TupleDescInitEntry(td, i, "c", INT8OID, -1, 0);
	sift_tupdesc_finalize(td);
	*out_ptr = MakeSingleTupleTableSlot(td, &TTSOpsVirtual);
	*out_ptr2 = MakeSingleTupleTableSlot(td, &TTSOpsMinimalTuple);
	*out_ptr3 = tuplesort_begin_heap(td, 3 - sk, att + sk, ops + sk, coll + sk, nf + sk, (int) mem_kb, NULL, TUPLESORT_NONE);
	MemoryContextSwitchTo(old));
}
SiftStatus sift_pg_f1_ord_sort_put(void *sput, int64 num, int64 num2, uint64 tid, bool knull, void *sort, SiftErrBuf *err) {
	CF_TRY(err, TupleTableSlot *sl = sput;
	ExecClearTuple(sl);
	sl->tts_values[0] = Int64GetDatum(num);
	sl->tts_values[1] = Int64GetDatum(num2);
	sl->tts_values[2] = Int64GetDatum((int64) tid);
	sl->tts_isnull[0] = false;
	sl->tts_isnull[1] = knull;
	sl->tts_isnull[2] = false;
	ExecStoreVirtualTuple(sl);
	tuplesort_puttupleslot(sort, sl));
}
SiftStatus sift_pg_f1_ord_sort_next(void *sget, void *sort, bool *out_flag, int64 *out_num, bool *out_flag2, int64 *out_num2, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, TupleTableSlot *sl = sget;
	*out_flag = tuplesort_gettupleslot(sort, true, false, sl, NULL);
	if (*out_flag)
	{
		slot_getallattrs(sl);
		*out_num = DatumGetInt64(sl->tts_values[0]);
		*out_flag2 = sl->tts_isnull[1];
		*out_num2 = *out_flag2 ? 0 : DatumGetInt64(sl->tts_values[1]);
		*out_value = (uint64) DatumGetInt64(sl->tts_values[2]);
	});
}
SiftStatus sift_pg_f1_ord_sort_end(void *sort, SiftErrBuf *err) { CF_TRY(err, tuplesort_end(sort)); }
SiftStatus sift_pg_f1_ord_sort_perform(void *sort, SiftErrBuf *err) { CF_TRY(err, tuplesort_performsort(sort)); }
SiftStatus sift_pg_f1_genericcostestimate(void *root, void *path, double loop_count, double *out_value, double *out_value2, double *out_value3, SiftErrBuf *err) {
	CF_TRY(err, GenericCosts gc = {0};
	genericcostestimate(root, path, loop_count, &gc);
	*out_value = gc.numIndexTuples;
	*out_value2 = gc.indexSelectivity;
	*out_value3 = gc.num_sa_scans);
}
SiftStatus sift_pg_f1_clauselist_selectivity(void *root, void *clauses, uint32 relid, double *out, SiftErrBuf *err) { CF_TRY(err, *out = clauselist_selectivity(root, clauses, relid, JOIN_INNER, NULL)); }
SiftStatus sift_pg_f1_clause_selectivity(void *root, void *clause, uint32 relid, double *out, SiftErrBuf *err) { CF_TRY(err, *out = clause_selectivity(root, clause, relid, JOIN_INNER, NULL)); }
SiftStatus sift_pg_f1_array_length(void *root, void *expr, double *out, SiftErrBuf *err) { CF_TRY(err, *out = estimate_array_length(root, expr)); }
SiftStatus sift_pg_f1_group_count(void *root, void *expr, double rows, double *out, SiftErrBuf *err) { CF_TRY(err, *out = estimate_num_groups(root, list_make1(expr), rows, NULL, NULL)); }
SiftStatus sift_pg_f1_has_useful_pathkeys(void *ptr, void *ptr2, bool *out_flag, SiftErrBuf *err) { CF_TRY(err, *out_flag = has_useful_pathkeys(ptr, ptr2)); }
SiftStatus sift_pg_f1_agg_rel_security_ok(void *ptr, void *ptr2, bool *out_flag, SiftErrBuf *err) { CF_TRY(err, *out_flag = agg_rel_security_ok(ptr, ptr2)); }
SiftStatus sift_pg_f1_contain_volatile_functions(void *clause, bool *out_flag, SiftErrBuf *err) { CF_TRY(err, *out_flag = contain_volatile_functions(clause)); }
SiftStatus sift_pg_f1_agg_unplanned_node_may_raise(void *ptr, bool *out_flag, SiftErrBuf *err) { CF_TRY(err, *out_flag = agg_unplanned_node_may_raise(ptr)); }
SiftStatus sift_pg_f1_contain_vars_of_level(void *ptr, bool *out_flag, SiftErrBuf *err) { CF_TRY(err, *out_flag = contain_vars_of_level(ptr, 0)); }
SiftStatus sift_pg_f1_scan_equal(void *rom, void *path, bool *out_flag, SiftErrBuf *err) { CF_TRY(err, *out_flag = equal(rom, path)); }
SiftStatus sift_pg_f1_f1a1_exec_param_of_parent(void *ptr, void *ptr2, bool *out_flag, SiftErrBuf *err) { CF_TRY(err, *out_flag = f1a1_exec_param_of_parent(ptr, ptr2)); }
SiftStatus sift_pg_f1_col_index_oid_engine(uint32 value2, uint32 *out_value, SiftErrBuf *err) { CF_TRY(err, *out_value = sift_col_index_oid_engine(value2)); }
SiftStatus sift_pg_f1_expr_type(void *clause, uint32 *out_value, SiftErrBuf *err) { CF_TRY(err, *out_value = exprType(clause)); }
SiftStatus sift_pg_f1_get_element_type(uint32 rtd, uint32 *out_value, SiftErrBuf *err) { CF_TRY(err, *out_value = get_element_type(rtd)); }
SiftStatus sift_pg_f1_scan_default_btree_opclass(uint32 var_type, uint32 *out_value, SiftErrBuf *err) { CF_TRY(err, *out_value = sift_default_btree_opclass(var_type)); }
SiftStatus sift_pg_f1_get_opclass_family(uint32 ropc, uint32 *out_value, SiftErrBuf *err) { CF_TRY(err, *out_value = get_opclass_family(ropc)); }
SiftStatus sift_pg_f1_get_opfamily_member(uint32 value2, uint32 value3, int32 num, uint32 *out_value, SiftErrBuf *err) { CF_TRY(err, *out_value = get_opfamily_member(value2, value3, value3, (StrategyNumber) num)); }
SiftStatus sift_pg_f1_get_op_opfamily_strategy(uint32 opno, uint32 ropf, uint32 *out_value, SiftErrBuf *err) { CF_TRY(err, *out_value = (uint32) get_op_opfamily_strategy(opno, ropf)); }
SiftStatus sift_pg_f1_estimate_expression_value(void *root, void *expr, void **out, SiftErrBuf *err) { CF_TRY(err, *out = estimate_expression_value(root, expr)); }
SiftStatus sift_pg_f1_operator_name(uint32 operator_oid, void **out, SiftErrBuf *err) { CF_TRY(err, *out = get_opname(operator_oid)); }
SiftStatus sift_pg_f1_xtime_pair(uint32 ltype, uint32 rtype, bool flag2, uint64 cval, int32 strat, bool *out_flag, int32 *out_num, int32 *out_strat, int64 *out_num2, SiftErrBuf *err) {
	CF_TRY(err, *out_strat = strat;
	*out_flag = xtime_pair(ltype, rtype);
	if (flag2)
	*out_num = xtime_bound(ltype, rtype, (Datum) cval, out_strat, out_num2));
}
SiftStatus sift_pg_f1_inspect_node(void *ptr, int32 *out_num, uint32 *out_value, uint32 *out_value2, void **out_ptr2, bool *out_flag, bool *out_flag2, uint64 *out_value3, int32 *out_num2, int32 *out_num3, int32 *out_num4, SiftErrBuf *err) {
	CF_TRY(
		err, Node *n = ptr; *out_num = !n						   ? 0
									   : IsA(n, OpExpr)			   ? 1
									   : IsA(n, ScalarArrayOpExpr) ? 2
									   : IsA(n, NullTest)		   ? 3
									   : IsA(n, Const)			   ? 4
									   : IsA(n, Var)			   ? 5
									   : IsA(n, RelabelType)	   ? 6
									   : IsA(n, BoolExpr)		   ? 7
									   : IsA(n, List)			   ? 8
									   : IsA(n, IndexPath)		   ? 9
									   : IsA(n, RestrictInfo)	   ? 10
									   : IsA(n, Param)			   ? 11
																   : -1;
		if (n && (IsA(n, OpExpr) || IsA(n, ScalarArrayOpExpr))) {
			*out_value = IsA(n, OpExpr) ? ((OpExpr *) n)->opno : ((ScalarArrayOpExpr *) n)->opno;
			*out_value2 = IsA(n, OpExpr) ? ((OpExpr *) n)->inputcollid : ((ScalarArrayOpExpr *) n)->inputcollid;
			*out_ptr2 = IsA(n, OpExpr) ? ((OpExpr *) n)->args : ((ScalarArrayOpExpr *) n)->args;
			*out_flag = IsA(n, ScalarArrayOpExpr) && ((ScalarArrayOpExpr *) n)->useOr;
			*out_flag2 = OidIsValid(*out_value2) && get_collation_isdeterministic(*out_value2);
		} else if (n && IsA(n, NullTest)) {
			*out_ptr2 = (void *) ((NullTest *) n)->arg;
			*out_flag = ((NullTest *) n)->argisrow;
			*out_flag2 = ((NullTest *) n)->nulltesttype == IS_NULL;
		} else if (n && IsA(n, Const)) {
			*out_value = ((Const *) n)->consttype;
			*out_value3 = (uint64) ((Const *) n)->constvalue;
			*out_flag = ((Const *) n)->constisnull;
		} else if (n && IsA(n, Var)) {
			*out_num2 = ((Var *) n)->varno;
			*out_num3 = ((Var *) n)->varattno;
			*out_num4 = ((Var *) n)->varlevelsup;
			*out_value = ((Var *) n)->vartype;
		} else if (n && (IsA(n, RelabelType) || IsA(n, BoolExpr) || IsA(n, RestrictInfo))) {
			*out_ptr2 = IsA(n, RelabelType) ? (void *) ((RelabelType *) n)->arg
						: IsA(n, BoolExpr)	? (void *) ((BoolExpr *) n)->args
											: (void *) ((RestrictInfo *) n)->clause;
			*out_value = IsA(n, RelabelType) ? ((RelabelType *) n)->resulttype : InvalidOid;
			*out_flag = IsA(n, BoolExpr) && ((BoolExpr *) n)->boolop == AND_EXPR;
			*out_flag2 = IsA(n, BoolExpr) && ((BoolExpr *) n)->boolop == OR_EXPR;
		});
}
void sift_pg_f1_path_info(void *ptr, void **out_ptr2, void **out_ptr3, void **out_ptr4, void **out_ptr5, void **out_ptr6, void **out_ptr7, bool *out_flag, bool *out_flag2, int32 *out_num, double *out_value) {
	IndexPath  *ip = ptr;
	Path	   *path = &ip->path;
	*out_ptr2 = ip->indexinfo;
	*out_ptr3 = ip->indexclauses;
	*out_ptr4 = ip->indexorderbys;
	*out_ptr5 = ip->indexorderbycols;
	*out_ptr6 = path->pathkeys;
	*out_ptr7 = PATH_REQ_OUTER(path);
	*out_flag = path->pathtype == T_IndexScan;
	*out_flag2 = path->pathtype == T_IndexOnlyScan;
	*out_num = (int32) ip->indexscandir;
	*out_value = path->total_cost;
}
void
sift_pg_f1_index_info(void *ptr, bool flag3, bool flag4, void **out_ptr2, void **out_ptr3, void **out_ptr4,
					  int **out_ptr5, void **out_ptr6, void **out_ptr7, void **out_ptr8, uint32 *out_value,
					  uint32 *out_value2, int32 *out_num, int32 *out_num2, double *out_value3, bool *out_flag,
					  bool *out_flag2)
{
	IndexOptInfo *ii = ptr;
	*out_ptr2 = ii->rel;
	*out_ptr3 = ii->indextlist;
	*out_ptr4 = ii->opfamily;
	*out_ptr5 = ii->indexkeys;
	*out_ptr6 = ii->indexcollations;
	*out_ptr7 = ii->canreturn;
	*out_ptr8 = ii->opcintype;
	*out_value = ii->indexoid;
	*out_value2 = ii->relam;
	*out_num = ii->nkeycolumns;
	*out_num2 = ii->ncolumns;
	*out_value3 = (double) ii->pages;
	*out_flag = ii->hypothetical;
	*out_flag2 = ii->indpred != NIL;
	if (flag3)
	ii->amhasgetbitmap = false;
	if (flag4)
	ii->amhasgettuple = false;
}
void
sift_pg_f1_scan_relation_info(void *ptr, bool flag, void *list, void **out_ptr2, void **out_ptr3, void **out_ptr4,
							  void **out_ptr5, void **out_ptr6, void **out_ptr7, uint32 *out_value, int32 *out_num,
							  double *out_value2, double *out_value3, double *out_value4)
{
	RelOptInfo *rel = ptr;
	if (flag)
	rel->indexlist = list;
	*out_ptr2 = rel->reltarget ? rel->reltarget->exprs : NIL;
	*out_ptr3 = rel->baserestrictinfo;
	*out_ptr4 = rel->indexlist;
	*out_ptr5 = rel->pathlist;
	*out_ptr6 = rel->relids;
	*out_ptr7 = rel->lateral_relids;
	*out_value = rel->relid;
	*out_num = (int32) rel->reloptkind;
	*out_value2 = (double) rel->pages;
	*out_value3 = rel->tuples;
	*out_value4 = rel->rows;
}
void
sift_pg_f1_query_info(void *ptr, void **out_ptr2, void **out_ptr3, void **out_ptr4, void **out_ptr5,
					  void **out_ptr6, void **out_ptr7, void **out_ptr8, bool *out_flag, bool *out_flag2,
					  bool *out_flag3, bool *out_flag4, bool *out_flag5)
{
	PlannerInfo *root = ptr;
	Query	   *q = root->parse;
	*out_ptr2 = root->parent_root;
	*out_ptr3 = root->simple_rel_array;
	*out_ptr4 = q->targetList;
	*out_ptr5 = q->jointree;
	*out_ptr6 = q->havingQual;
	*out_ptr7 = q->jointree ? q->jointree->quals : NULL;
	*out_ptr8 = q->jointree ? q->jointree->fromlist : NIL;
	*out_flag = root->parent_root != NULL && root->parent_root->simple_rel_array == NULL;
	*out_flag2 = q->hasAggs || q->groupClause != NIL || q->groupingSets != NIL || q->distinctClause != NIL || q->hasWindowFuncs;
	*out_flag3 = q->groupClause == NIL && q->groupingSets == NIL && q->distinctClause == NIL && !q->hasWindowFuncs && q->sortClause == NIL;
	*out_flag4 = q->sortClause != NIL && (q->limitCount != NULL || q->limitOffset != NULL);
	*out_flag5 = q->hasSubLinks || q->hasRowSecurity;
}
void sift_pg_f1_indexquals(void *ic, int32 *out_num, void **out_ptr) {
	const void *node = ic;
	*out_num = ((const IndexClause *) node)->indexcol;
	*out_ptr = ((const IndexClause *) node)->indexquals;
}
void sift_pg_f1_pseudoconstant(void *ptr, void **out_ptr2, void **out_ptr3, bool *out_flag) {
	const void *node = ptr;
	{
		const RestrictInfo *ri = node;
		*out_ptr2 = ri->clause;
		*out_ptr3 = ri->required_relids;
		*out_flag = ri->pseudoconstant;
	}
}
void sift_pg_f1_resname(void *te0, void **out_ptr, void **out_ptr2) {
	const void *node = te0;
	*out_ptr = ((const TargetEntry *) node)->expr;
	*out_ptr2 = ((const TargetEntry *) node)->resname;
}
void sift_pg_f1_planner_rt_fetch(uint32 rel_r, void *root, uint32 *out_value, bool *out_flag) {
	{
		RangeTblEntry *rte = planner_rt_fetch(rel_r, (PlannerInfo *) root);
		*out_value = rte->relid;
		*out_flag = rte->inh;
	}
}
SiftStatus sift_pg_f1_datum_get_array_type_p(uint64 ki, bool flag, void **out_ptr, uint32 *out_value, uint32 *out_value2, int32 *out_num, void **out_ptr2, void **out_ptr3, int32 *out_num2, SiftErrBuf *err) {
	CF_TRY(err, ArrayType  *arr = DatumGetArrayTypeP((Datum) ki);
	Oid			et = ARR_ELEMTYPE(arr);
	*out_ptr = arr;
	*out_value = et;
	*out_value2 = (uint32) VARSIZE(arr);
	*out_num = ArrayGetNItems(ARR_NDIM(arr), ARR_DIMS(arr));
	if (flag)
	{
		int16		ln;
		bool		bv;
		char		al;
		Datum	   *el = NULL;
		bool	   *nl = NULL;
		int			n = 0;
		get_typlenbyvalalign(et, &ln, &bv, &al);
		deconstruct_array(arr, et, ln, bv, al, &el, &nl, &n);
		*out_ptr2 = el;
		*out_ptr3 = nl;
		*out_num2 = n;
	});
}
SiftStatus sift_pg_f1_scan_datum_get_text_pp(uint64 ki, void **out_ptr, uint32 *out_value, SiftErrBuf *err) {
	CF_TRY(err, text	   *t = DatumGetTextPP((Datum) ki);
	*out_ptr = VARDATA_ANY(t);
	*out_value = (uint32) VARSIZE_ANY_EXHDR(t));
}
SiftStatus sift_pg_f1_pull_varattnos(void *ptr, void *rest, uint32 sh, void **out_ptr, SiftErrBuf *err) {
	CF_TRY(err, *out_ptr = ptr;
	Bitmapset  *bm = *out_ptr;
	pull_varattnos(rest, sh, &bm);
	*out_ptr = bm);
}
SiftStatus sift_pg_f1_bms_copy(void *ptr2, void **out_ptr, SiftErrBuf *err) { CF_TRY(err, *out_ptr = (void *) bms_copy(ptr2)); }
SiftStatus sift_pg_f1_bms_del_member(void *fk, int32 num, void **out_ptr, SiftErrBuf *err) { CF_TRY(err, *out_ptr = (void *) bms_del_member(fk, num)); }
SiftStatus sift_pg_f1_bms_union(void *ptr2, void *ptr3, void **out_ptr, SiftErrBuf *err) { CF_TRY(err, *out_ptr = (void *) bms_union(ptr2, ptr3)); }
SiftStatus sift_pg_f1_scan_lappend(void *stored, void *ptr2, void **out_ptr, SiftErrBuf *err) { CF_TRY(err, *out_ptr = (void *) lappend(stored, ptr2)); }
void sift_pg_f1_bms_is_member(int32 num, void *sc, bool *out_flag) { *out_flag = bms_is_member(num, sc); }
void sift_pg_f1_bms_is_empty(void *ptr, bool *out_flag) { *out_flag = bms_is_empty(ptr); }
void sift_pg_f1_bms_equal(void *ptr, void *ptr2, bool *out_flag) { *out_flag = bms_equal(ptr, ptr2); }
void sift_pg_f1_bms_next_member(void *atts, int32 an, int32 *out_num) { *out_num = bms_next_member(atts, an); }
SiftStatus sift_pg_f1_list_concat(void *rhq, void *rsq, void **out_ptr, SiftErrBuf *err) { CF_TRY(err, *out_ptr = (void *) list_concat(rhq, rsq)); }
SiftStatus sift_pg_f1_list_make1(void *ptr2, void **out_ptr, SiftErrBuf *err) { CF_TRY(err, *out_ptr = (void *) list_make1(ptr2)); }
SiftStatus sift_pg_f1_list_delete_nth_cell(void *ptr2, int32 num, void **out_ptr, SiftErrBuf *err) { CF_TRY(err, *out_ptr = (void *) list_delete_nth_cell(ptr2, num)); }
SiftStatus sift_pg_f1_lappend_oid(void *lst, uint32 value, void **out_ptr, SiftErrBuf *err) { CF_TRY(err, *out_ptr = (void *) lappend_oid(lst, value)); }
SiftStatus sift_pg_f1_copy_index(void *ptr, void *ptr2, void **out_ptr3, SiftErrBuf *err) {
	CF_TRY(err, const IndexOptInfo *ii = ptr;
	IndexOptInfo *oi = makeNode(IndexOptInfo);
	memcpy(oi, ii, sizeof(IndexOptInfo));
	oi->amhasgettuple = true;
	oi->indextlist = NIL;
	foreach_node(TargetEntry, te, ii->indextlist)
	{
		te = flatCopyTargetEntry(te);
		if (oi->indextlist == NIL)
		te->resname = pstrdup(ptr2);
		oi->indextlist = lappend(oi->indextlist, te);
	}
	*out_ptr3 = oi);
}
SiftStatus sift_pg_f1_create_path(void *eq, void **out_ptr, SiftErrBuf *err) {
	CF_TRY(err, IndexClause *ic = makeNode(IndexClause);
	ic->rinfo = eq;
	ic->indexquals = list_make1(eq);
	*out_ptr = list_make1(ic));
}
SiftStatus sift_pg_f1_build_expression_pathkey(void *root, void *expr, uint32 operator_oid, void *relids, void **out, SiftErrBuf *err) { CF_TRY(err, *out = build_expression_pathkey(root, expr, operator_oid, relids, false)); }
SiftStatus sift_pg_f1_truncate_pathkeys(void *root, void *rel, void *keys, void **out, SiftErrBuf *err) { CF_TRY(err, *out = truncate_useless_pathkeys(root, rel, keys)); }
SiftStatus
sift_pg_f1_index_path(void *root, void *idx, void *clauses, void *order, void *cols, void *keys, int32 dir,
					  bool only, void *outer, double loops, void **out, SiftErrBuf *err)
{
	CF_TRY(err, *out = create_index_path(root, idx, clauses, order, cols, keys, (ScanDirection) dir, only, outer,
										 loops, false));
}
SiftStatus sift_pg_f1_bitmap_heap_path(void *root, void *rel, void *path, void *outer, void **out, SiftErrBuf *err) { CF_TRY(err, *out = create_bitmap_heap_path(root, rel, path, outer, 1.0, 0)); }
SiftStatus sift_pg_f1_add_path(void *rel, void *ptr, SiftErrBuf *err) { CF_TRY(err, add_path(rel, ptr)); }
SiftStatus sift_pg_f1_wt_begin(void *ptr2, int32 mode, void **out_ptr, SiftErrBuf *err) { CF_TRY(err, *out_ptr = (void *) sift_wt_begin(ptr2, (SiftWriteMode) mode)); }
SiftStatus
sift_pg_f1_col_merge_from(void *ptr2, void *ptr3, void *in_arr, int32 nin, int32 n_base, void **out_ptr,
						  int32 *out_num, SiftErrBuf *err)
{
	CF_TRY(err, *out_ptr = (void *) sift_col_merge_from(ptr2, ptr3, in_arr, nin, n_base, out_num));
}
SiftStatus sift_pg_f1_conn_fill_begin(void *ptr2, void *cx, uint64 br, void **out_ptr, SiftErrBuf *err) { CF_TRY(err, *out_ptr = (void *) sift_conn_fill_begin(ptr2, cx, br)); }
SiftStatus sift_pg_f1_scan_scope_specs(void *rel, void **out_ptr, SiftErrBuf *err) { CF_TRY(err, *out_ptr = (void *) sift_scope_specs(rel)); }
SiftStatus sift_pg_f1_wt_finish(void *wt, SiftErrBuf *err) { CF_TRY(err, (sift_wt_finish(wt))); }
SiftStatus sift_pg_f1_wt_release(void *wt, void *rel, int32 nrel, SiftErrBuf *err) { CF_TRY(err, (sift_wt_release(wt, rel, nrel))); }
SiftStatus sift_pg_f1_store_init_meta_ex(void *wt, uint32 hash, SiftErrBuf *err) { CF_TRY(err, (sift_store_init_meta_ex(wt, 0, 0, hash, SIFT_COL_META_FLAG))); }
SiftStatus sift_pg_f1_conn_fill_end(void *fl, SiftErrBuf *err) { CF_TRY(err, (sift_conn_fill_end(fl))); }
SiftStatus sift_pg_f1_scan_cbatch_add(void *batch, void *row, SiftErrBuf *err) { CF_TRY(err, (sift_cbatch_add(batch, row))); }
SiftStatus sift_pg_f1_cbatch_add_scoped(void *sb, void *src, uint32 value, int32 num, int64 num2, void *scols, SiftErrBuf *err) { CF_TRY(err, (sift_cbatch_add_scoped(sb, src, value, num, num2, scols))); }
SiftStatus sift_pg_f1_list_lookup_format1(void *ptr, SiftErrBuf *err) { CF_TRY(err, (sift_list_lookup_format1(ptr))); }
SiftStatus sift_pg_f1_col_track_reconcile(void *ptr, SiftErrBuf *err) { CF_TRY(err, (sift_col_track_reconcile(ptr))); }
SiftStatus sift_pg_f1_publish_segments(void *segs, int32 nsegs, void *ptr, SiftErrBuf *err) {
	CF_TRY(err, F1A1Publish pub = {segs, nsegs};
	sift_dir_update(ptr, &(SiftDirChange) {.fn = f1a1_publish_cb, .arg = &pub, .nadd = nsegs, .extra = InvalidBuffer}));
}
SiftStatus
sift_pg_f1_col_merge_slice(void *idx, void *inputs, int32 n, uint32 slice, int32 nslices, int32 npart, int32 nmax,
						   void *dst, SiftErrBuf *err)
{
	CF_TRY(err, sift_col_merge_slice(idx, inputs, n, slice, nslices, npart, nmax, dst));
}
SiftStatus sift_pg_f1_col_merge_switch(void *idx, void *inputs, int32 n, void *dst, int32 nout, int64 start, int32 npart, SiftErrBuf *err) { CF_TRY(err, sift_col_merge_switch(idx, inputs, n, dst, nout, start, 0, npart, NULL, NULL)); }
SiftStatus sift_pg_f1_col_merge_writer_budget(int32 workers, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_col_merge_writer_budget(workers)); }
SiftStatus sift_pg_f1_maint_budget(int32 parts, int32 divisor, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, parts, divisor)); }
SiftStatus sift_pg_f1_scope_multiplicity(void *ptr, int32 num, void **out_ptr2, double *out_value, SiftErrBuf *err) {
	CF_TRY(err, SiftScopeSpecs *sp = sift_scope_specs(ptr);
	*out_ptr2 = sp;
	*out_value = sp && num >= 0 && num < sp->n ? sp->s[num]->max_multiplicity : 0.0);
}
SiftStatus sift_pg_f1_build_scan(void *heap, void *idx, void *info, void *state, double *out, SiftErrBuf *err) { CF_TRY(err, *out = table_index_build_scan(heap, idx, info, false, true, f1a1_build_cb, state, NULL)); }
SiftStatus
sift_pg_f1_build_range(void *heap, void *idx, void *info, void *state, void *scan, uint32 first, uint32 count,
					   double *out, SiftErrBuf *err)
{
	CF_TRY(err, *out = table_index_build_range_scan(heap, idx, info, true, false, false, first, count,
													f1a1_build_cb, state, scan));
}
SiftStatus
sift_pg_f1_price_scan(void *heap, void *idx, void *info, void *state, uint32 first, uint32 count, double *out,
					  SiftErrBuf *err)
{
	CF_TRY(err, *out = table_index_build_range_scan(heap, idx, info, false, false, false, first, count,
													f1a1_price_cb, state, NULL));
}
SiftStatus
sift_pg_f1_sample_scan(void *heap, void *idx, void *info, void *state, uint32 first, uint32 count, double *out,
					   SiftErrBuf *err)
{
	CF_TRY(err, *out = table_index_build_range_scan(heap, idx, info, false, false, false, first, count,
													f1a1_sample_cb, state, NULL));
}
SiftStatus sift_pg_f1_table_beginscan_strat(void *heap, void *snapshot, uint32 st, uint32 cnt, void **out_ptr, SiftErrBuf *err) {
	CF_TRY(err, TableScanDesc sc = table_beginscan_strat(heap, snapshot, 0, NULL, true, false);
	heap_setscanlimits(sc, st, cnt);
	*out_ptr = sc);
}
SiftStatus sift_pg_f1_scan_table_relation_estimate_size(void *heap, uint32 *out_value, double *out_value2, double *out_value3, SiftErrBuf *err) { CF_TRY(err, table_relation_estimate_size(heap, NULL, out_value, out_value2, out_value3)); }
SiftStatus sift_pg_f1_scan_read_buffer(void *heap, uint32 blk, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Buffer		buf = ReadBuffer(heap, blk);
	Page		pg;
	uint64		cnt = 0;
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	pg = BufferGetPage(buf);
	for (OffsetNumber off = FirstOffsetNumber, last = PageGetMaxOffsetNumber(pg); off <= last; off++)
	cnt += ItemIdIsNormal(PageGetItemId(pg, off));
	UnlockReleaseBuffer(buf);
	*out_value = cnt);
}
SiftStatus sift_pg_f1_progress_increment(int32 param, int64 delta, SiftErrBuf *err) { CF_TRY(err, pgstat_progress_parallel_incr_param(param, delta)); }
SiftStatus sift_pg_f1_progress_update(int32 param, int64 value, SiftErrBuf *err) { CF_TRY(err, pgstat_progress_update_param(param, value)); }
SiftStatus sift_pg_f1_build_heap_total(void *heap, SiftErrBuf *err) { CF_TRY(err, sift_build_heap_total(heap)); }
SiftStatus sift_pg_f1_push_latest(SiftErrBuf *err) { CF_TRY(err, PushActiveSnapshot(GetLatestSnapshot())); }
SiftStatus sift_pg_f1_pop_snapshot(SiftErrBuf *err) { CF_TRY(err, PopActiveSnapshot()); }
SiftStatus sift_pg_f1_scan_register_snapshot(bool transaction, void **out, SiftErrBuf *err) { CF_TRY(err, *out = RegisterSnapshot(transaction ? GetTransactionSnapshot() : GetLatestSnapshot())); }
SiftStatus sift_pg_f1_scan_unregister_snapshot(void *snap, SiftErrBuf *err) { CF_TRY(err, UnregisterSnapshot(snap)); }
SiftStatus sift_pg_f1_build_log(bool flag, void *cm, SiftErrBuf *err) { CF_TRY(err, elog(flag ? LOG : DEBUG1, "%s", (const char *) cm)); }
SiftStatus sift_pg_f1_prepare_temp_tablespaces(double *out_value, int32 *out_num, int32 *out_num2, SiftErrBuf *err) {
	CF_TRY(err, Oid			ts[8];
	int			n;
	double		room = -1;
	PrepareTempTablespaces();
	n = GetTempTablespaces(ts, lengthof(ts));
	for (int i = 0; i < Max(n, 1); i++)
	{
		char		path[MAXPGPATH];
		char	   *sl;
		struct statvfs sv;
		TempTablespacePath(path, n > 0 ? ts[i] : InvalidOid);
		if (statvfs(path, &sv) != 0 && ((sl = strrchr(path, '/')) == NULL || (*sl = '\0', statvfs(path, &sv) != 0)))
		continue;
		room = room < 0 ? (double) sv.f_bavail * sv.f_frsize : Min(room, (double) sv.f_bavail * sv.f_frsize);
	}
	*out_value = room;
	*out_num = n;
	*out_num2 = temp_file_limit);
}
void sift_pg_f1_build_env_info(int32 *out_num, int32 *out_num2, int32 *out_num3, bool *out_flag, uint32 *out_value, uint64 *out_value2, uint64 *out_value3, void **out_ptr) {
	*out_num = maintenance_work_mem;
	*out_num2 = NBuffers;
	*out_num3 = min_parallel_table_scan_size;
	*out_flag = sift_col_journal_empty;
	*out_value = sift_col_building;
	*out_value2 = (uint64) MaxAllocSize;
	*out_value3 = (uint64) offsetof(ColScanAcc, sum);
	*out_ptr = NULL;
}
void sift_pg_f1_col_ambuild(uint32 rmeta) { ((void) (sift_col_building = rmeta)); }
void sift_pg_f1_colb_scan_watch(void *acc) { ((void) (f1a1_scan_acc = acc, sift_cenc_scan_hook = acc ? f1a1_scan_add : NULL)); }
SiftStatus sift_pg_f1_scan_mem_init_sub(void *mt, void *name, void *cx, uint64 budget, SiftErrBuf *err) { CF_TRY(err, (sift_mem_init_sub(mt, name, cx, false, (Size) budget))); }
SiftStatus sift_pg_f1_scan_mem_assert_within(void *mt, SiftErrBuf *err) { CF_TRY(err, (sift_mem_assert_within(mt))); }
void sift_pg_f1_scan_get_current_statement_start_timestamp(int64 *out_num, void **out_ptr, uint64 *out_value) {
	*out_num = GetCurrentStatementStartTimestamp();
	*out_ptr = TopMemoryContext;
	/* check-complexity: allow mem-alloc-hot: a census or a budget check; the call is not per row */
	*out_value = (uint64) MemoryContextMemAllocated(TopMemoryContext, true);
}
void sift_pg_f1_memory_context_mem_allocated(void *cx, void **out_ptr, void **out_ptr2, void **out_ptr3, uint64 *out_value) {
	MemoryContext c = cx;
	*out_ptr = (void *) c->name;
	*out_ptr2 = c->firstchild;
	*out_ptr3 = c->nextchild;
	*out_value = (uint64) MemoryContextMemAllocated(c, false);
}
void sift_pg_f1_ii_broken_hot_chain(void *info, bool flag3, bool flag4, bool *out_flag, bool *out_flag2, int32 *out_num) {
	IndexInfo  *ii = info;
	*out_flag = ii->ii_Concurrent;
	*out_flag2 = ii->ii_Predicate != NIL;
	*out_num = ii->ii_ParallelWorkers;
	if (flag3)
	ii->ii_ParallelWorkers = 0;
	if (flag4)
	ii->ii_BrokenHotChain = true;
}
SiftStatus sift_pg_f1_build_alloc(double value, double value2, void **out_ptr, SiftErrBuf *err) {
	CF_TRY(err, IndexBuildResult *res = palloc0(sizeof(IndexBuildResult));
	res->heap_tuples = value;
	res->index_tuples = value2;
	*out_ptr = res);
}
void sift_pg_f1_get_heapam_table_am_routine(void *heap, int64 *out_num, bool *out_flag, bool *out_flag2, double *out_value, uint32 *out_value2) {
	Relation	h = heap;
	*out_num = h->pgstat_info == NULL ? 0 : h->pgstat_info->counts.blocks_fetched;
	*out_flag = h->rd_tableam == GetHeapamTableAmRoutine();
	*out_flag2 = h->rd_createSubid == InvalidSubTransactionId && h->rd_newRelfilelocatorSubid == InvalidSubTransactionId;
	*out_value = h->rd_rel->reltuples;
	*out_value2 = h->rd_locator.relNumber;
}
SiftStatus sift_pg_f1_define_custom_enum_variable(SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		static const struct config_enum_entry opts[] = {{"auto", SIFT_BUILD_SOURCE_AUTO, false}, {"heap", SIFT_BUILD_SOURCE_HEAP, false}, {NULL, 0, false}};
		DefineCustomEnumVariable("sift.col_build_source", "Where CREATE INDEX and REINDEX of a sift_col index take their rows from: auto or heap.", "auto prices the paths and says its choice in a NOTICE; heap always scans the heap.", &sift_col_build_source, SIFT_BUILD_SOURCE_AUTO, opts, PGC_USERSET, 0, NULL, NULL, NULL);
#endif
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_pg_f1_scan_get_access_strategy(bool flag, void *rel, bool flag2, void *feed, uint64 btrun_sz, void **out_ptr, void **out_ptr2, SiftErrBuf *err) {
	CF_TRY(err, BufferAccessStrategy strat = flag ? GetAccessStrategy(BAS_BULKREAD) : NULL;
	*out_ptr = strat;
	*out_ptr2 = read_stream_begin_relation(READ_STREAM_MAINTENANCE, strat, rel, MAIN_FORKNUM, flag2 ? f1a1_feed_next : f1a1_probe_next, feed, (Size) btrun_sz));
}
SiftStatus sift_pg_f1_read_stream_next_buffer(void *st, bool flag, int32 *out_num, bool *out_flag2, void **out_ptr, uint32 *out_value, SiftErrBuf *err) {
	CF_TRY(err, void	   *pb = NULL;
	Buffer		buf = read_stream_next_buffer(st, flag ? &pb : NULL);
	*out_num = buf;
	*out_flag2 = BufferIsValid(buf);
	*out_ptr = pb;
	if (*out_flag2)
	*out_value = BufferGetBlockNumber(buf));
}
SiftStatus sift_pg_f1_read_stream_end(bool flag, bool flag2, int32 rn, void *st, void *strat, SiftErrBuf *err) {
	CF_TRY(err, if (flag || flag2)
	(flag ? ReleaseBuffer : UnlockReleaseBuffer)(rn);
	else
	{
		read_stream_end(st);
		if (strat)
		FreeAccessStrategy(strat);
	});
}
void sift_pg_f1_instr_time_set_current(uint64 lo, bool flag, uint64 hi, uint64 *out_value, double *out_value2, uint64 *out_lo) {
	*out_lo = lo;
	instr_time	t;
	INSTR_TIME_SET_CURRENT(t);
	*out_value = (uint64) pgBufferUsage.shared_blks_read;
	*out_value2 = INSTR_TIME_GET_MICROSEC(t);
	*out_lo = flag ? pg_prng_uint64_range(&pg_global_prng_state, *out_lo, hi) : 0;
}
SiftStatus sift_pg_f1_bt_get_endpoint(bool flag, void *bt, uint32 next_blk, void *strat, int32 *out_num, bool *out_flag2, void **out_ptr, uint32 *out_value, bool *out_flag3, uint32 *out_value2, uint32 *out_value3, SiftErrBuf *err) {
	CF_TRY(err, Buffer		buf = flag ? _bt_get_endpoint(bt, 0, false) : ReadBufferExtended(bt, MAIN_FORKNUM, next_blk, RBM_NORMAL, strat);
	if (!flag)
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	*out_num = buf;
	*out_flag2 = BufferIsValid(buf);
	if (*out_flag2)
	{
		Page		pg = BufferGetPage(buf);
		BTPageOpaque opq = BTPageGetOpaque(pg);
		*out_ptr = pg;
		*out_value = opq->btpo_next;
		*out_flag3 = !P_IGNORE(opq) && P_ISLEAF(opq);
		*out_value2 = P_FIRSTDATAKEY(opq);
		*out_value3 = PageGetMaxOffsetNumber(pg);
	});
}
void sift_pg_f1_page_get_item_id(void *pg, uint32 off, bool want_key, void *bt, bool *out_flag, void **out_ptr, bool *out_flag2, int32 *out_num, uint32 *out_value, uint64 *out_value2, bool *out_flag3) {
	ItemId		id = PageGetItemId(pg, (OffsetNumber) off);
	*out_flag = ItemIdIsDead(id);
	if (!*out_flag)
	{
		IndexTuple	itup = (IndexTuple) PageGetItem(pg, id);
		*out_ptr = itup;
		*out_flag2 = BTreeTupleIsPosting(itup);
		*out_num = *out_flag2 ? BTreeTupleGetNPosting(itup) : 1;
		*out_value = *out_flag2 ? 0 : ItemPointerGetBlockNumber(&itup->t_tid);
		if (want_key)
		*out_value2 = (uint64) index_getattr(itup, 1, RelationGetDescr((Relation) bt), out_flag3);
	}
}
void sift_pg_f1_item_pointer_get_block_number(void *rit, int32 pi, uint32 *out_value) { *out_value = ItemPointerGetBlockNumber(BTreeTupleGetPostingN((IndexTuple) rit, pi)); }
SiftStatus sift_pg_f1_index_getprocinfo(void *bt, void **out, SiftErrBuf *err) { CF_TRY(err, *out = index_getprocinfo(bt, 1, BTORDER_PROC)); }
SiftStatus sift_pg_f1_bulk_strategy(void **out, SiftErrBuf *err) { CF_TRY(err, *out = GetAccessStrategy(BAS_BULKREAD)); }
void sift_pg_f1_release_strategy(void *strategy) { FreeAccessStrategy(strategy); }
SiftStatus sift_pg_f1_scan_item_pointer_set(int32 num, uint32 blk, uint32 off, void *heap, void *snap, void *slot, void *info, void *estate, void *vals, void *isnull, bool *out_flag, SiftErrBuf *err) {
	CF_TRY(err, ItemPointerData hit;
	HeapTupleData ht;
	Buffer		buf = num;
	ItemPointerSet(&hit, blk, (OffsetNumber) off);
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	*out_flag = heap_hot_search_buffer(&hit, heap, buf, snap, &ht, NULL, true);
	LockBuffer(buf, BUFFER_LOCK_UNLOCK);
	if (*out_flag)
	{
		IncrBufferRefCount(buf);
		ExecStorePinnedBufferHeapTuple(&ht, slot, buf);
		FormIndexDatum(info, slot, estate, vals, isnull);
	});
}
SiftStatus sift_pg_f1_create_executor_state(void *slot, void **out_ptr, void **out_ptr2, SiftErrBuf *err) {
	CF_TRY(err, EState	   *es = CreateExecutorState();
	ExprContext *ec = GetPerTupleExprContext(es);
	ec->ecxt_scantuple = slot;
	*out_ptr = es;
	*out_ptr2 = ec);
}
SiftStatus sift_pg_f1_reset_expr_context(void *ec, SiftErrBuf *err) { CF_TRY(err, (ResetExprContext((ExprContext *) ec))); }
SiftStatus sift_pg_f1_scan_free_executor_state(void *estate, SiftErrBuf *err) { CF_TRY(err, (FreeExecutorState(estate))); }
SiftStatus sift_pg_f1_exec_clear_tuple(void *slot, SiftErrBuf *err) { CF_TRY(err, ((void) ExecClearTuple(slot))); }
SiftStatus sift_pg_f1_scan_check_for_interrupts(SiftErrBuf *err) { CF_TRY(err, CHECK_FOR_INTERRUPTS()); }
SiftStatus sift_pg_f1_datum_estimate_space(uint64 bd, bool attbyval, int32 attlen, uint64 *out_value, void **out_ptr, SiftErrBuf *err) {
	CF_TRY(err, char	   *p = *out_ptr;
	*out_value = (uint64) datumEstimateSpace((Datum) bd, false, attbyval, (int16) attlen);
	*out_ptr = p);
}
SiftStatus sift_pg_f1_datum_serialize(void *kp, uint64 bd, bool attbyval, int32 attlen, void **out_kp, SiftErrBuf *err) {
	CF_TRY(err, *out_kp = kp;
	char	   *p = *out_kp;
	datumSerialize((Datum) bd, false, attbyval, (int16) attlen, &p);
	*out_kp = p);
}
SiftStatus sift_pg_f1_datum_restore(void *ptr, uint64 *out_value, void **out_ptr, SiftErrBuf *err) {
	CF_TRY(err, *out_ptr = ptr;
	char	   *p = *out_ptr;
	bool		isn = false;
	*out_value = (uint64) datumRestore(&p, &isn);
	*out_ptr = p);
}
SiftStatus sift_pg_f1_scan_get_base_type(void *ptr, uint32 rtd, bool flag, uint32 *out_value, uint32 *out_value2, bool *out_flag2, int32 *out_num, int32 *out_num2, uint32 *out_value3, bool *out_flag3, SiftErrBuf *err) {
	CF_TRY(err, Relation	bt = ptr;
	*out_value = rtd != InvalidOid ? getBaseType(rtd) : InvalidOid;
	*out_value2 = (flag && *out_value != InvalidOid) ? GetDefaultOpClass(*out_value, BTREE_AM_OID) : InvalidOid;
	if (bt != NULL)
	{
		Form_pg_index ix = bt->rd_index;
		*out_flag2 = bt->rd_rel->relam == BTREE_AM_OID;
		*out_num = ix->indkey.values[0];
		*out_num2 = bt->rd_indoption[0];
		*out_value3 = bt->rd_opfamily[0];
		*out_flag3 = ix->indisvalid && ix->indisready && ix->indislive && RelationGetIndexPredicate(bt) == NIL && (!ix->indcheckxmin || TransactionIdPrecedes(HeapTupleHeaderGetXmin(bt->rd_indextuple->t_data), TransactionXmin));
	});
}
SiftStatus sift_pg_f1_scan_scan_key_entry_initialize(void *ptr, bool rg, bool flag, uint64 value, bool flag2, uint64 value2, void *heap, void *snap, void **out_ptr2, SiftErrBuf *err) {
	CF_TRY(err, ScanKeyData keys[2];
	int			nk = 0;
	Relation	bt = ptr;
	Oid			tp = bt->rd_opcintype[0];
	if (rg)
	ScanKeyEntryInitialize(&keys[nk++], SK_ISNULL | SK_SEARCHNULL, 1, BTEqualStrategyNumber, InvalidOid, InvalidOid, InvalidOid, (Datum) 0);
	if (flag)
	ScanKeyInit(&keys[nk++], 1, BTGreaterEqualStrategyNumber, get_opcode(get_opfamily_member(bt->rd_opfamily[0], tp, tp, BTGreaterEqualStrategyNumber)), (Datum) value);
	if (flag2)
	ScanKeyInit(&keys[nk++], 1, BTLessStrategyNumber, get_opcode(get_opfamily_member(bt->rd_opfamily[0], tp, tp, BTLessStrategyNumber)), (Datum) value2);
	*out_ptr2 = sift_index_beginscan(heap, bt, snap, nk);
	index_rescan(*out_ptr2, keys, nk, NULL, 0));
}
SiftStatus sift_pg_f1_reindex_is_processing_index(void *ptr, bool flag2, void *vers, bool *out_flag, uint32 *out_value, uint32 *out_value2, SiftErrBuf *err) {
	CF_TRY(err, Relation	idx = ptr;
	{
		*out_flag = ReindexIsProcessingIndex(RelationGetRelid(idx));
		if (flag2)
		{
			Relation	cr = table_open(RelationRelationId, AccessShareLock);
			ScanKeyData sk;
			SysScanDesc sc;
			HeapTuple	tp;
			ScanKeyInit(&sk, Anum_pg_class_oid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationGetRelid(idx)));
			sc = systable_beginscan(cr, ClassOidIndexId, true, SnapshotAny, 1, &sk);
			while (HeapTupleIsValid(tp = systable_getnext(sc)))
			{
				Form_pg_class f = (Form_pg_class) GETSTRUCT(tp);
				(void) sift_rs_f1a1_cb(14, vers, (void *) (uintptr_t) f->relfilenode, (void *) (uintptr_t) f->reltablespace, (void *) (uintptr_t) sift_key_from_tid(&tp->t_self), sift_key_from_tid(&tp->t_data->t_ctid));
			}
			systable_endscan(sc);
			table_close(cr, AccessShareLock);
		}
		*out_value = MyDatabaseTableSpace;
		*out_value2 = MyDatabaseId;
	});
}
SiftStatus sift_pg_f1_col_rel_file_view(void *ptr, uint32 spc, uint32 db, uint32 relnum, void **out_ptr2, SiftErrBuf *err) {
	CF_TRY(err, Relation	idx = ptr;
	*out_ptr2 = sift_col_rel_file_view(idx, &(RelFileLocator) {.spcOid = spc, .dbOid = db, .relNumber = relnum}));
}
SiftStatus sift_pg_f1_col_rel_file_view_close(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, Relation	idx = ptr;
	sift_col_rel_file_view_close(idx));
}
SiftStatus sift_pg_f1_meta_peek_format(void *view, int32 *out_num, uint32 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Relation	idx = view;
	{
		SiftMetaPeek pk = sift_meta_peek_format(idx);
		*out_num = (int32) pk.status;
		*out_value = pk.major;
	});
}
SiftStatus sift_pg_f1_seg_set_xstamp(void *ptr, uint32 next, SiftErrBuf *err) { CF_TRY(err, sift_seg_set_xstamp(ptr, (SiftXStamp) {next, InvalidTransactionId, 0})); }
