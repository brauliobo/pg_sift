/*
 * agg/hybrid/store.c - what Sift Hybrid Scan and Sift Hybrid Aggregate do the same way (agg/hybrid/state.h): the right hand sides of the query and of the quals are evaluated when the scan
 * starts (and again after a rescan, when a parameter changed): the query binds, the keys of the index quals and the predicates of agg/hybrid/quals.h are made, and an adaptive scan takes the
 * direction the bound query makes cheaper (sift_hybrid_pick), with the document frequency of the query, the granules the zone maps leave and the share of the rows the bound quals keep.
 *
 * check-memory: allow-allocs every array here follows one chunk of hits or one batch of rows, which the byte budget of the bridge and the granule bound
 */
#include "postgres.h"

#include "access/relation.h"
#include "access/tableam.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "parser/parse_relation.h"
#include "storage/predicate.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "agg/hybrid/state.h"
#include "core/compat.h"
#include "core/sift.h"
#include "core/memtrack.h"

ItemPointerData
sift_hybrid_tid_of(SiftKey key)
{
	ItemPointerData tid;

	sift_f2_tid_set(&tid, key);
	return tid;
}

/* The clauses of the heap's are in terms of the scan tuple (the entries of custom_scan_tlist): its Var entries are the columns of the heap's row, the others are not read */
static void
load_scan_slot(HybridState *st)
{
	TupleTableSlot *ss = st->css.ss.ss_ScanTupleSlot;
	int			i = 0;

	ExecClearTuple(ss);
	foreach_node(TargetEntry, te, st->scan_tlist)
	{
		ss->tts_isnull[i] = true;
		if (IsA(te->expr, Var))
			ss->tts_values[i] = slot_getattr(st->heapslot, ((Var *) te->expr)->varattno, &ss->tts_isnull[i]);
		i++;
	}
	ExecStoreVirtualTuple(ss);
}

/* The heap's judgment of a TID: visible (the version is fetched into heapslot, its TID kept) and, with quals, passing the structured quals */
bool
sift_hybrid_heap_check(void *arg, SiftKey key, bool quals)
{
	HybridState *st = arg;
	ExprContext *econtext = st->qual_econtext;
	ItemPointerData tid = sift_hybrid_tid_of(key);

	if (!sift_vis_fetch(&st->vis, &tid, st->heapslot))
		return false;
	st->fetched = true;
	st->fetched_tid = tid;
	if (!quals)
		return true;
	ResetExprContext(econtext);
	econtext->ecxt_outertuple = st->heapslot;
	if (!ExecQual(st->heap_quals, econtext))
		return false;
	if (st->residual_state == NULL && (st->exists_state == NULL || st->hints_exact))
		return true;
	load_scan_slot(st);
	econtext->ecxt_scantuple = st->css.ss.ss_ScanTupleSlot;
	return ExecQual(st->residual_state, econtext) && (st->hints_exact || ExecQual(st->exists_state, econtext));
}

static text *
index_text(void *arg)
{
	HybridState *st = arg;
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS];

	FormIndexDatum(st->iinfo, st->heapslot, st->css.ss.ps.state, values, isnull);
	return isnull[0] ? NULL : DatumGetTextPP(values[0]);
}

static bool
with_text(HybridState *st, ItemPointer tid, bool want_doc, text **doc)
{
	return sift_rank_verify_doc(&st->vis, st->heapslot, tid, want_doc, doc, index_text, st);
}

bool
sift_hybrid_verify_a(void *arg, ItemPointer tid, bool want_doc, text **doc)
{
	HybridState *st = arg;

	st->fetched = false;
	if (!sift_hybrid_a_accept(st->run, sift_f2_tid(tid)))
		return false;
	if (st->fetched)
		*tid = st->fetched_tid;
	return with_text(st, tid, want_doc, doc);
}

/* B with a few hits: the heap decides each, as the standard plan does, and the store is not read */
bool
sift_hybrid_verify_point(void *arg, ItemPointer tid, bool want_doc, text **doc)
{
	HybridState *st = arg;

	st->point_verifies++;
	return sift_hybrid_heap_check(st, sift_f2_tid(tid), true) && with_text(st, tid, want_doc, doc);
}

void
sift_hybrid_or_remember(HybridState *st, SiftKey key)
{
	if (st->or_taken.n < st->or_taken_max)
		sift_u64set_add(&st->or_taken, key);
	else
		st->or_overflow = true;
}

bool
sift_hybrid_rest_row(HybridState *st, ItemPointer tid)
{
	ExprContext *econtext = st->qual_econtext;

	if (sift_u64set_has(&st->or_taken, sift_f2_tid(tid)) || !sift_vis_fetch(&st->vis, tid, st->heapslot) ||
		sift_u64set_has(&st->or_taken, sift_f2_tid(tid)))
		return false;
	if (!st->or_overflow)
		return true;
	ResetExprContext(econtext);
	econtext->ecxt_outertuple = st->heapslot;
	return !ExecQual(st->heap_quals, econtext);
}

bool
sift_hybrid_verify_rest(void *arg, ItemPointer tid, bool want_doc, text **doc)
{
	return sift_hybrid_rest_row(arg, tid) && with_text(arg, tid, want_doc, doc);
}

bool
sift_hybrid_verify_b(void *arg, ItemPointer tid, bool want_doc, text **doc)
{
	return with_text(arg, tid, want_doc, doc);
}

bool
sift_hybrid_recheck_tid(HybridState *st, ItemPointer tid)
{
	MemoryContext old = MemoryContextSwitchTo(st->chunk_cxt);
	text	   *doc;
	bool		match = with_text(st, tid, true, &doc) && sift_plan_recheck(st->plan, doc);

	MemoryContextSwitchTo(old);
	MemoryContextReset(st->chunk_cxt);
	return match;
}

bool
sift_hybrid_next_candidate(void *arg, SiftKey *key, float4 *score)
{
	HybridState *st = arg;

	while (sift_match_keys_next(&st->matches, key, score))
	{
		ItemPointerData tid = sift_hybrid_tid_of(*key);
		MemoryContext old;
		text	   *doc;
		bool		match;

		CHECK_FOR_INTERRUPTS();
		if (!st->matches.pm.recheck || sift_page_sure(&st->matches.pm, ItemPointerGetOffsetNumber(&tid)))
			return true;
		old = MemoryContextSwitchTo(st->chunk_cxt);
		match = with_text(st, &tid, true, &doc) && sift_plan_recheck(st->plan, doc);
		MemoryContextSwitchTo(old);
		MemoryContextReset(st->chunk_cxt);
		if (match)
			return true;
	}
	return false;
}

static SiftHybridScan
scan_of(HybridState *st, const SiftTidBridge *br)
{
	return (SiftHybridScan) {.heap = st->heap,.index = st->store_index,.snap = st->css.ss.ps.state->es_snapshot,.keys = st->scan_keys,.nkeys = st->nscan,
		.ext_preds = st->ext_preds,.n_ext_preds = st->n_ext_preds,.leaves = br || st->scan_columns ? st->leaves : NULL,.nleaves = br || st->scan_columns ? st->nleaves : 0,.bridge = br,
		.granules_seen = &st->granules_seen,.granules_skipped = &st->granules_skipped,.parts_skipped = &st->parts_skipped,.heap_decide = br && st->heap_decide,
		.quals = st->table_quals};
}

static void
col_scan(HybridState *st, const SiftTidBridge *br, SiftHybridSink sink, void *sink_arg)
{
	const SiftHybridScan s = scan_of(st, br);

	st->ops->hybrid->scan(&s, sink, sink_arg);
}

static void
store_scan_quals(void *arg, SiftHybridSink sink, void *sink_arg)
{
	col_scan(arg, NULL, sink, sink_arg);
}

static void
store_scan_bridge(void *arg, const SiftTidBridge *br, SiftHybridSink sink, void *sink_arg, SiftHybridStats *stats)
{
	HybridState *st = arg;

	col_scan(st, br, sink, sink_arg);
	stats->granules_seen = st->granules_seen;
	stats->granules_skipped = st->granules_skipped;
}

bool
sift_hybrid_next_hit(void *arg, SiftKey *key, float4 *score)
{
	HybridState *st = arg;
	ItemPointerData tid;

	if (!sift_rank_next(st->rank, &tid, score))
		return false;
	*key = sift_f2_tid(&tid);
	return true;
}

/* A Var of the rows the scan hands over (INDEX_VAR over the custom scan's tlist) as the heap's column, or as the column of the store's index it is */
typedef struct VarMap
{
	List	   *tlist;
	Relation	index;			/* NULL: the heap's column, of range table entry varno */
	bool		table;			/* the Var of a sift_table's attribute: its store is numbered by the attributes */
	int			varno;			/* OUTER_VAR: the heap's row is the outer tuple of the quals (its slot is not the node's scan slot); 1: the relation estimate_bound plans */
} VarMap;

static Node *
map_var(Node *node, VarMap *m)
{
	if (node == NULL)
		return NULL;
	if (IsA(node, Var) && ((Var *) node)->varno == INDEX_VAR)
	{
		Var		   *v = (Var *) list_nth_node(TargetEntry, m->tlist, ((Var *) node)->varattno - 1)->expr;

		if (m->table)
			return (Node *) makeVar(INDEX_VAR, v->varattno, v->vartype, v->vartypmod, v->varcollid, 0);
		if (m->index == NULL)
			return (Node *) makeVar(m->varno, v->varattno, v->vartype, v->vartypmod, v->varcollid, 0);
		for (int i = 0; i < m->index->rd_index->indnatts; i++)
			if (m->index->rd_index->indkey.values[i] == v->varattno)
				return (Node *) makeVar(INDEX_VAR, i + 1, v->vartype, v->vartypmod, v->varcollid, 0);
		SIFT_INVARIANT(false, "sift: a column of a qual of the hybrid scan is not in its store");
	}
	return expression_tree_mutator(node, map_var, m);
}

static bool
has_extern_param(Node *node, void *context)
{
	return node != NULL && ((IsA(node, Param) && ((Param *) node)->paramkind == PARAM_EXTERN) || expression_tree_walker(node, has_extern_param, context));
}

static void
init_quals(HybridState *st, CustomScan *cs)
{
	List	   *qinfo = lsecond(cs->custom_private),
			   *quals = list_copy_tail(cs->custom_exprs, st->nqueries),
			   *heap_forms = NIL,
			   *residual_forms = NIL,
			   *exists_forms = NIL,
			   *rel_forms = NIL;
	VarMap		to_heap = {cs->custom_scan_tlist, NULL, false, OUTER_VAR},
				to_rel = {cs->custom_scan_tlist, NULL, false, 1},
				to_index = {cs->custom_scan_tlist, st->store_index, st->is_table, 0};
	int			i = 0;

	foreach_ptr(Expr, q, quals)
	{
		SiftHybQual hq = {list_nth_int(qinfo, 3 * i), list_nth_int(qinfo, 3 * i + 1), list_nth_int(qinfo, 3 * i + 2) != 0};

		switch (hq.kind)
		{
			case SHQ_KEYSET:
				st->hint_caps = lappend_int(st->hint_caps, list_nth_int(qinfo, 3 * i + 2));
				st->hint_quals = lappend(st->hint_quals, map_var((Node *) q, &to_index));
				rel_forms = lappend(rel_forms, map_var((Node *) q, &to_rel));
				break;
			case SHQ_RESIDUAL:
				residual_forms = lappend(residual_forms, q);
				break;
			case SHQ_EXISTS:
				exists_forms = lappend(exists_forms, q);
				break;
			case SHQ_STD:
				st->pushed_quals = lappend(st->pushed_quals, q);
				heap_forms = lappend(heap_forms, map_var((Node *) q, &to_heap));
				rel_forms = lappend(rel_forms, map_var((Node *) q, &to_rel));
				st->std_quals = lappend(st->std_quals, map_var((Node *) q, &to_index));
				break;
			default:
				st->pushed_quals = lappend(st->pushed_quals, q);
				heap_forms = lappend(heap_forms, map_var((Node *) q, &to_heap));
				rel_forms = lappend(rel_forms, map_var((Node *) q, &to_rel));
				SIFT_INVARIANT(!st->is_table, "sift: a sift_table takes only standard quals in a hybrid scan");
				{
					int			leaf = sift_col_rel(st->store_index)->first[hq.col + 1];
					bool		has_arrlen = sift_col_def_arrlen_head(&sift_col_rel(st->store_index)->schema->cols[leaf]);

					st->ext = lappend(st->ext, sift_hybrid_ext_init(&st->css.ss.ps, &hq, q, leaf, has_arrlen));
				}
		}
		i++;
	}
	st->heap_quals = ExecInitQual(heap_forms, &st->css.ss.ps);
	if (has_extern_param((Node *) heap_forms, NULL))
		st->priced_quals = rel_forms;
	st->residual_state = ExecInitQual(residual_forms, &st->css.ss.ps);
	st->exists_state = ExecInitQual(exists_forms, &st->css.ss.ps);
	st->nexists = list_length(exists_forms);
}

/* The values of a key set: one of more than the store takes as an IN list is left to the quals the rows are tested by */
static int
key_set_size(const ScanKeyData *sk)
{
	ArrayType  *a;

	if (!(sk->sk_flags & SK_SEARCHARRAY))
		return 0;
	a = DatumGetArrayTypeP(sk->sk_argument);
	return ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a));
}

/* The share of the rows a key set of n values keeps, over the SIFT_HYB_ARRAY_GUESS values the planner assumed of one it cannot see; all the rows for a set the store does not take */
static double
key_set_scale(const HybridState *st, int n, int cap)
{
	return (n > cap ? st->est[0] : n) / (double) SIFT_HYB_ARRAY_GUESS;
}

/*
 * The key sets of the tenant EXISTS go to the store when the query has more hits than a point bridge holds (or the scan reads the store first): a few hits are tested by the
 * EXISTS of the plan, and the sub-select of a set is then never run. A set the store does not take (NULL, or more values than it takes as an IN list) is left to the EXISTS too.
 */
static void
take_hints(HybridState *st)
{
	bool		pays;

	st->hints_taken = 0;
	st->hints_exact = false;
	if (st->nhint == 0)
		return;
	pays = (!st->adaptive && st->dir == SIFT_HYB_COL_TO_BM25) || sift_plan_docs(st->plan) > SIFT_TIDB_POINT_MAX;
	if (pays && st->nhrt > 0)
		ExecIndexEvalRuntimeKeys(st->rt_econtext, st->hint_rtkeys, st->nhrt);
	foreach_int(cap, st->hint_caps)
	{
		const int k = foreach_current_index(cap);
		int			n = pays && !(st->hint_keys[k].sk_flags & SK_ISNULL) ? key_set_size(&st->hint_keys[k]) : INT_MAX;

		st->key_scale *= key_set_scale(st, n, cap);
		if (n <= cap)
		{
			st->scan_keys[st->nscan++] = st->hint_keys[k];
			st->hints_taken++;
		}
	}
	st->hints_exact = st->nexists > 0 && st->hints_taken == st->nhint && st->nhint == st->nexists;
}

/* The right hand sides of the quals and the query are values now: the keys of the index quals, the predicates of the others; false when a value leaves no row */
static bool
eval_quals(HybridState *st)
{
	ExprContext *ec = st->rt_econtext;
	Size		remaining = (Size) work_mem * 1024 / 2;
	int			n = 0;

	ResetExprContext(ec);
	st->exact_quals = true;
	st->n_ext_preds = 0;
	if (st->nrt > 0)
		ExecIndexEvalRuntimeKeys(ec, st->rtkeys, st->nrt);
	for (int k = 0; k < st->nkeys; k++)
		if ((st->keys[k].sk_flags & (SK_ISNULL | SK_SEARCHNULL | SK_SEARCHNOTNULL)) == SK_ISNULL)
			return false;
	st->scan_keys = MemoryContextAlloc(st->cxt, Max(st->nkeys + st->nhint, 1) * sizeof(ScanKeyData));
	st->nscan = 0;
	st->key_scale = 1.0;
	{
		const int	acl_max = Max(sift_hyb_acl_push_max(Max(st->nkeys, 1), 8), 1);

		for (int i = 0; i < st->nrt; i++)
			if (key_set_size(st->rtkeys[i].scan_key) > 0)
				st->key_scale *= key_set_scale(st, key_set_size(st->rtkeys[i].scan_key), acl_max);
		for (int k = 0; k < st->nkeys; k++)
			if (key_set_size(&st->keys[k]) > acl_max || !sift_hybrid_key_exact(st->store_index, &st->keys[k]))
				st->exact_quals = false;
			else
				st->scan_keys[st->nscan++] = st->keys[k];
	}
	st->ext_preds = MemoryContextAlloc(st->cxt, Max(2 * list_length(st->ext), 1) * sizeof(SiftColPred));
	foreach_ptr(SiftHybExt, e, st->ext)
	{
		sift_hybrid_ext_eval(e, ec, st->cxt, &remaining);
		if (e->unsat)
			return false;
		st->exact_quals &= !e->to_heap;
		for (int i = 0; i < e->npreds; i++)
			st->ext_preds[n++] = e->pred[i];
	}
	st->n_ext_preds = n;
	return true;
}

/* The granules of the store that the bound structured quals leave after its key ranges, zones and skipping indexes */
static double
surviving_granules(HybridState *st)
{
	if (st->is_table)
		return st->est[2];
	{
		const SiftHybridScan s = scan_of(st, NULL);

		return (double) st->ops->hybrid->survey(&s);
	}
}

/* The estimate the planner made, with what the bound values say: the documents the query matches and the granules the structured quals leave */
bool
sift_hybrid_has_store_quals(const HybridState *st)
{
	return st->is_table ? st->ops->hybrid->table_has_preds(st->table_quals) : st->nscan > 0 || st->n_ext_preds > 0;
}

typedef struct HybridVisCand
{
	BlockNumber blk;
	int			row;
} HybridVisCand;

static int
hybrid_vis_cand_cmp(const void *a, const void *b)
{
	const HybridVisCand *x = a,
			   *y = b;

	if (x->blk != y->blk)
		return x->blk < y->blk ? -1 : 1;
	return x->row < y->row ? -1 : x->row > y->row;
}

/* The rows of b left in live that the heap shows: the rows of an all-visible page are no heap check while the store trusts the map for b, the others are grouped by block */
void
sift_hybrid_visible_batch(void *arg, const SiftHybridBatch *b, uint64 *live)
{
	HybridState *st = arg;
	const uint64 *tid = b->tid;
	const int	n = b->n;
	int			m = 0,
				ndirty = 0;
	BlockNumber *blocks = palloc(Max(n, 1) * sizeof(BlockNumber));
	int		   *row = palloc(Max(n, 1) * sizeof(int));
	HybridVisCand *dirty = NULL;
	uint64	   *allvis;

	for (int i = 0; i < n; i++)
		if (live[i / 64] >> (i % 64) & 1)
		{
			row[m] = i;
			blocks[m++] = (BlockNumber) (tid[i] >> 16);
		}
	allvis = palloc(((m + 63) / 64 + 1) * sizeof(uint64));
	sift_vis_blocks_allvisible(&st->vis, blocks, m, allvis);
	if (b->vm_trusted != NULL && !b->vm_trusted(b->vm_arg))
		memset(allvis, 0, ((m + 63) / 64 + 1) * sizeof(uint64));
	for (int j = 0; j < m; j++)
		if (!(allvis[j / 64] >> (j % 64) & 1))
		{
			if (dirty == NULL)
				dirty = palloc(Max(m, 1) * sizeof(HybridVisCand));
			dirty[ndirty++] = (HybridVisCand) {blocks[j], row[j]};
		}
	if (ndirty > 0)
	{
		qsort(dirty, ndirty, sizeof(HybridVisCand), hybrid_vis_cand_cmp);
		for (int i = 0, j; i < ndirty; i = j)
		{
			uint64		offmask[SIFT_OFFMASK_WORDS] = {0};

			for (j = i + 1; j < ndirty && dirty[j].blk == dirty[i].blk; j++)
				;
			for (int k = i; k < j; k++)
			{
				uint32		off = (uint32) (tid[dirty[k].row] & 0xFFFF);

				if (off > 0 && off <= SIFT_OFFMASK_WORDS * 64)
					offmask[(off - 1) / 64] |= UINT64CONST(1) << ((off - 1) % 64);
			}
			(void) sift_vis_filter_page(&st->vis, dirty[i].blk, offmask);
			for (int k = i; k < j; k++)
			{
				uint32		off = (uint32) (tid[dirty[k].row] & 0xFFFF);

				if (off == 0 || off > SIFT_OFFMASK_WORDS * 64 ||
					!((offmask[(off - 1) / 64] >> ((off - 1) % 64)) & 1))
					live[dirty[k].row / 64] &= ~(UINT64CONST(1) << (dirty[k].row % 64));
			}
		}
		pfree(dirty);
	}
	pfree(blocks);
	pfree(row);
	pfree(allvis);
}

/* The share of the rows the bound quals keep, as the planner estimates them with the values of their parameters: a relation of its own planned for the heap, as plan_cluster_use_sort does */
static double
estimate_bound(HybridState *st)
{
	Query	   *query = makeNode(Query);
	PlannerInfo *root = makeNode(PlannerInfo);
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	Node	   *quals = copyObject((Node *) st->priced_quals);

	query->commandType = CMD_SELECT;
	root->parse = query;
	root->glob = makeNode(PlannerGlobal);
	root->glob->boundParams = st->css.ss.ps.state->es_param_list_info;
	root->query_level = 1;
	root->planner_cxt = CurrentMemoryContext;
	root->wt_param_id = -1;
	root->join_domains = list_make1(makeNode(JoinDomain));
	rte->rtekind = RTE_RELATION;
	rte->relid = RelationGetRelid(st->heap);
	rte->relkind = RELKIND_RELATION;
	rte->rellockmode = AccessShareLock;
	rte->inFromCl = true;
	query->rtable = list_make1(rte);
	addRTEPermissionInfo(&query->rteperminfos, rte);
	setup_simple_rel_arrays(root);
	build_simple_rel(root, 1, NULL);
	return clauselist_selectivity(root, (List *) estimate_expression_value(root, quals), 1, JOIN_INNER, NULL);
}

static double
bound_selectivity(HybridState *st)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift hybrid bound selectivity", ALLOCSET_SMALL_SIZES),
				old = MemoryContextSwitchTo(cx);
	const double sel = estimate_bound(st);

	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return sel;
}

SiftHybridDir
sift_hybrid_pick_direction(HybridState *st, bool agg)
{
	const double granules = Max(st->est[1], 1.0);
	const double col_granules = Min(granules, surviving_granules(st));
	const double raw_sel = st->priced_quals != NIL ? bound_selectivity(st) : st->est[4];
	const double gran_sel = sift_hybrid_has_store_quals(st) ? col_granules / granules : 1.0;
	const double sel_col = Min(1.0, Min(raw_sel * st->key_scale, gran_sel));
	const double docs = sift_plan_docs(st->plan);
	SiftHybridEst e = {
		.host = st->host,.rows = st->est[0],.granules = granules,.col_granules = col_granules,.heap_fetch = st->est[3],
		.row_fetch = st->host == SIFT_HYB_HOST_TABLE ? SIFT_HYB_TABLE_ROW : st->est[3],.sel_col = sel_col,
		.sel_bm25 = Min(1.0, docs / Max(st->est[0], 1.0)),.postings = Max(sift_plan_est_postings(st->plan), docs),.limit = st->est[5],.hit_budget = work_mem * 1024.0,
		.ranked = list_nth_int(linitial(((CustomScan *) st->css.ss.ps.plan)->custom_private), SIFT_HYBP_RANKED) != 0,.has_col_quals = sift_hybrid_has_store_quals(st),
		.covered = st->covered,.sel_acl = 1.0,.has_residual = st->residual,.agg_mode = agg,.reads_score = st->scored,.allvisfrac = st->est[6],.heap_blocks = st->est[7]
	};

	return sift_hybrid_pick(&e);
}

bool
sift_hybrid_runtime_route(HybridState *st, bool agg)
{
	if (st->plan != NULL && sift_plan_docs(st->plan) == 0)
	{
		st->empty = true;
		if (st->adaptive)
		{
			st->dir = SIFT_HYB_BM25_TO_COL;
			st->resolved = true;
		}
		return false;
	}
	if (!st->is_table && sift_hybrid_has_store_quals(st) && surviving_granules(st) == 0.0)
	{
		st->empty = true;
		if (st->adaptive)
		{
			st->dir = SIFT_HYB_COL_TO_BM25;
			st->resolved = true;
		}
		return false;
	}
	if (st->adaptive)
	{
		st->dir = sift_hybrid_pick_direction(st, agg);
		st->resolved = true;
	}
	else if (st->dir == SIFT_HYB_COL_TO_BM25 && !sift_hybrid_has_store_quals(st))
		st->dir = SIFT_HYB_BM25_TO_COL;
	return true;
}

bool
sift_hybrid_rows_exact(const HybridState *st)
{
	return st->exact_quals && st->residual_state == NULL && (st->exists_state == NULL || st->hints_exact);
}

void
sift_hybrid_open(HybridState *st, CustomScan *cs, EState *estate, Relation heap)
{
	PlanState  *ps = &st->css.ss.ps;
	List	   *ints = linitial(cs->custom_private),
			   *estc = lthird_node(List, cs->custom_private);
	IndexArrayKeyInfo *arrkeys = NULL;
	int			narr = 0;

	st->dir = (SiftHybridDir) list_nth_int(ints, SIFT_HYBP_DIR);
	st->host = (SiftHybridHost) list_nth_int(ints, SIFT_HYBP_HOST);
	st->adaptive = st->dir == SIFT_HYB_ADAPTIVE;
	st->text_oid = (Oid) list_nth_int(ints, SIFT_HYBP_TEXT_INDEX);
	st->store_oid = (Oid) list_nth_int(ints, SIFT_HYBP_STORE_OID);
	st->k = list_nth_int(ints, SIFT_HYBP_K);
	st->ranked = list_nth_int(ints, SIFT_HYBP_RANKED) != 0;
	st->ties = list_nth_int(ints, SIFT_HYBP_TIES) != 0;
	st->residual = list_nth_int(ints, SIFT_HYBP_RESIDUAL) != 0;
	st->covered = list_nth_int(ints, SIFT_HYBP_COVERED) != 0;
	st->nqueries = list_length(ints) > SIFT_HYBP_NQUERIES ? list_nth_int(ints, SIFT_HYBP_NQUERIES) : 1;
	for (int i = 0; i < SIFT_NHYBE; i++)
		st->est[i] = DatumGetFloat8(castNode(Const, list_nth(estc, i))->constvalue);
	st->queries = palloc(Max(st->nqueries, 1) * sizeof(ExprState *));
	for (int i = 0; i < st->nqueries; i++)
		st->queries[i] = ExecInitExpr((Expr *) list_nth(cs->custom_exprs, i), ps);
	st->heap = heap;
	st->heap_decide = true;
	st->scan_tlist = cs->custom_scan_tlist;
	st->text_index = index_open(st->text_oid, AccessShareLock);
	st->is_table = st->host == SIFT_HYB_HOST_TABLE;
	st->ops = sift_store_ops_require(st->is_table ? RelationGetRelid(heap) : st->store_oid, st->is_table);
	if (st->is_table)
		st->ops->schema(RelationGetRelid(heap), true, &st->tsch);
	else
		st->store_index = index_open(st->store_oid, AccessShareLock);
	st->iinfo = BuildIndexInfo(st->text_index);
	st->qual_econtext = CreateExprContext(estate);
	st->rt_econtext = CreateExprContext(estate);
	st->heapslot = table_slot_create(st->heap, NULL);
	st->cxt = sift_mem_allocset_create(estate->es_query_cxt, "sift hybrid scan");
	init_quals(st, cs);
	if (st->is_table)
		st->table_quals = st->ops->zone->compile_quals(heap, st->std_quals, NIL, estate->es_query_cxt);
	else
	{
		ExecIndexBuildScanKeys(ps, st->store_index, st->std_quals, false, &st->keys, &st->nkeys, &st->rtkeys, &st->nrt, &arrkeys, &narr);
		SIFT_INVARIANT(narr == 0, "sift: the index of a hybrid scan takes an array qual as one key");
		ExecIndexBuildScanKeys(ps, st->store_index, st->hint_quals, false, &st->hint_keys, &st->nhint, &st->hint_rtkeys, &st->nhrt, &arrkeys, &narr);
		SIFT_INVARIANT(narr == 0, "sift: the index of a hybrid scan takes an array qual as one key");
	}
	st->store = (SiftHybridStore) {.host = st->host,.hot_chains = !st->is_table,.exact_quals = true,.arg = st,.scan_quals = store_scan_quals,.scan_bridge = store_scan_bridge};
}

void
sift_hybrid_close(HybridState *st)
{
	ExecDropSingleTupleTableSlot(st->heapslot);
	index_close(st->text_index, AccessShareLock);
	if (st->store_index != NULL)
		index_close(st->store_index, AccessShareLock);
}

bool
sift_hybrid_bind(HybridState *st)
{
	EState	   *estate = st->css.ss.ps.state;
	MemoryContext old = MemoryContextSwitchTo(st->cxt);
	text	  **qtexts;

	st->started = true;
	PredicateLockRelation(st->heap, estate->es_snapshot);
	st->or_col_empty = !eval_quals(st);
	st->empty = st->or_col_empty && st->dir != SIFT_HYB_OR;
	qtexts = palloc(Max(st->nqueries, 1) * sizeof(text *));
	for (int i = 0; i < st->nqueries; i++)
	{
		bool		isnull;
		Datum		d = ExecEvalExprSwitchContext(st->queries[i], st->rt_econtext, &isnull);

		if (st->empty || isnull)
		{
			st->empty = true;
			MemoryContextSwitchTo(old);
			return false;
		}
		qtexts[i] = DatumGetTextPP(d);
	}
	st->chunk_cxt = sift_mem_allocset_create(st->cxt, "sift hybrid chunk");
	if (st->par.sh != NULL)
	{
		Size		blen = 0;
		const void *blob = sift_par_get_bind(&st->par, &blen);

		st->ist = sift_state_open_dir(st->text_index, st->cxt, sift_shared_dir(blob));
	}
	else if (st->shared_dir != NULL)
		st->ist = sift_state_open_shared(st->text_index, st->cxt, st->shared_dir);
	else
		st->ist = sift_state_open(st->text_index, st->cxt);
	st->bound_queries = MemoryContextAlloc(st->cxt, Max(st->nqueries, 1) * sizeof(SiftQuery *));
	for (int i = 0; i < st->nqueries; i++)
		st->bound_queries[i] = sift_state_query(st->ist, VARDATA_ANY(qtexts[i]), VARSIZE_ANY_EXHDR(qtexts[i]));
	if (st->par.sh != NULL)
		st->plan = sift_plan_bind(st->ist, st->bound_queries, st->nqueries, 0);
	else if (st->adaptive || st->dir != SIFT_HYB_COL_TO_BM25 || st->par_b_only)
		st->plan = sift_plan_bind(st->ist, st->bound_queries, st->nqueries, SIFT_BIND_SCORE);
	if (!st->or_col_empty)
		take_hints(st);
	if (st->plan == NULL && !sift_hybrid_has_store_quals(st))
		st->plan = sift_plan_bind(st->ist, st->bound_queries, st->nqueries, SIFT_BIND_SCORE);
	MemoryContextSwitchTo(old);
	return true;
}

void
sift_hybrid_bind_candidates(HybridState *st, const SiftTidBridge *bridge, bool scored)
{
	if (st->plan == NULL)
		st->plan = sift_plan_bind_bridge(st->ist, st->bound_queries, st->nqueries, scored ? SIFT_BIND_SCORE : 0, bridge);
	else
		sift_plan_set_tidbridge(st->plan, bridge);
	if (!scored)
		st->matches.it = sift_iter_begin(st->plan);
}

void
sift_hybrid_open_visibility(HybridState *st)
{
	sift_vis_begin(&st->vis, st->heap, st->css.ss.ps.state->es_snapshot, st->text_index, sift_plan_dir_version(st->plan));
	st->vis_open = true;
}

void
sift_hybrid_finish(HybridState *st)
{
	if (!st->started)
		return;
	if (st->rank)
		sift_rank_end(st->rank);
	if (st->vis_open)
		sift_vis_end(&st->vis);
	if (st->ist)
		sift_state_close(st->ist);
	if (st->matches.it)
		sift_iter_end(st->matches.it);
	st->matches = (SiftMatchKeys) {0};
	if (st->or_rows)
	{
		tuplestore_end(st->or_rows);
		ExecDropSingleTupleTableSlot(st->or_slot);
		st->or_rows = NULL;
	}
	if (st->or_taken.key)
		sift_u64set_free(&st->or_taken);
	st->or_taken.key = NULL;
	st->or_overflow = false;
	if (st->run)
	{
		st->stats = st->run->stats;
		st->stats.granules_skipped = st->granules_skipped;
		sift_hybrid_end(st->run);
	}
	if (BufferIsValid(st->vmbuf))
		ReleaseBuffer(st->vmbuf);
	st->vmbuf = InvalidBuffer;
	st->rank = NULL;
	st->plan = NULL;
	st->run = NULL;
	st->ist = NULL;
	st->vis_open = false;
	st->started = false;
}
