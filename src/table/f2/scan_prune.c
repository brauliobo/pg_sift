/*
 * table/f2/scan_prune.c - the granules a plain scan of a sift_table (a SeqScan, under a SELECT, an UPDATE or a DELETE) does not read: its store-decidable quals that precede any qual that can raise, run a volatile function, or need an executor parameter
 * become predicates on the leaves, and a granule whose zone of a leaf says no row passes one of them is skipped before a byte of it is decoded. The SeqScan keeps every qual and judges each row it
 * gets: the zones only take away granules no row of which it would keep. A granule some column delta of the snapshot patches in a column of the quals keeps no zone that holds for it, and is read.
 * In a granule that is read, a row whose stored integer or float value of an attribute a predicate refuses (the column decoded with the patches the slot would show) gets no slot either.
 *
 * The scan of a SeqScan is begun by the executor at its first row, with no keys: the scans of the plan that the quals can prune are begun when the statement starts, with the predicates, and the
 * executor takes the scan it finds. A parallel scan and the scan of an EvalPlanQual recheck read every granule.
 */
#include "postgres.h"

#include "access/parallel.h"
#include "access/xact.h"
#include "executor/executor.h"
#include "lib/ilist.h"
#include "nodes/execnodes.h"
#include "nodes/nodeFuncs.h"
#include "storage/predicate.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "agg/safety.h"
#include "col/f2/f2.h"
#include "col/f2/marks.h"
#include "col/f2/slab_view.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/pred/pred.h"
#include "col/f2/store/schema.h"
#include "col/f2/store/scan.h"
#include "core/catalog.h"
#include "core/compat.h"
#include "core/meta_peek.h"
#include "core/popcount.h"
#include "core/store/table_qual.h"
#include "table/dispatch.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/scan_prune.h"
#include "table/f2/tbl.h"

struct SiftTblF2Prune
{
	SiftColPred *preds;
	SiftPredSet *psets;
	int			npreds;
	SiftF2Rel	f;
	SiftF2KeySet keys;
	SiftKeyPlan plan;
	uint64		attnum_bloom;	/* of the attributes of the quals, and of the TID remaps: a column delta with any of them leaves its granule to the rows */
};

static ExecutorStart_hook_type prev_executor_start;

static bool
key_pruning(const SiftTblF2Prune *p, const SiftPartitionEntry *e, const SiftPartDesc *d)
{
	return p != NULL && (p->plan.state == SIFT_KEY_PLAN_RANGES || p->keys.n_in_vals > 0) && (e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 && !sift_f2_slab_desc(d);
}

bool
sift_tbl_f2_prune_part(const SiftTblF2Prune *p, const SiftPartitionEntry *e, const SiftPartDesc *d)
{
	return key_pruning(p, e, d) && !sift_f2_part_overlaps(d, &p->keys);
}

int
sift_tbl_f2_prune_spans(const SiftTblF2Prune *p, Relation rel, SiftF2Store *store, const SiftPartitionEntry *e, const SiftPartDesc *d, SiftF2Spans *spans)
{
	bool		prune = key_pruning(p, e, d);
	uint32		ngranules = d->ngranules;

	if (prune || ngranules == 0)
	{
		SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open(rel, store, d, (uint32) e->part_id));
		int			nspans = -1;

		if (prune && pin->col_map == NULL)
			nspans = sift_f2_granule_spans(rel, pin->part, &p->f, &p->keys, &p->plan, spans, CurrentMemoryContext);
		ngranules = pin->part->hdr.ngranules;
		sift_f2_pin_unhold(pin);
		if (nspans >= 0)
			return nspans;
	}
	spans->items = spans->local;
	spans->local[0][0] = 0;
	spans->local[0][1] = ngranules;
	return ngranules > 0;
}

bool
sift_tbl_f2_prune_granule(const SiftTblF2Prune *p, Relation rel, const SiftF2Store *store, SiftF2PartPin *pin, uint32 g, const SiftColDeltaGranMap *gm)
{
	return (gm == NULL || (gm->attnum_bloom & p->attnum_bloom) == 0) && sift_f2_store_zones_exclude(rel, store, pin, p->preds, p->npreds, g, p->psets);
}

/* The integer or float column of the granule that holds the attribute of a predicate as the slot reads it (sift_f2_slot_store), decoded; false for any other leaf, which the rows judge */
static bool
attr_view(SiftF2GranuleBuf *gb, const SiftColPred *pr, ColView *v)
{
	const SiftF2Store *store = gb->store;
	const SiftF2ColMap *map = gb->pin->col_map;
	const int	leaf = pr->col,
				attno = store->leaf_attno[leaf],
				phys = sift_cmap_direct_col(map, leaf);
	const SiftCellKind kind = store->kinds[leaf];

	if (store->att_first[attno] != leaf || phys < 0 || (kind != SIFT_CELL_INT && kind != SIFT_CELL_F8) || (map != NULL && map->phys_kind[leaf] != kind) ||
		sift_f2_pred_nleaves(store->schema->cols, pr) != 1)
		return false;
	if (!gb->col_decoded[phys])
		sift_f2_gbuf_decode(gb, phys, kind);
	*v = (ColView) {.kind = kind,.isnull = gb->col_isnull[phys],.tag = gb->col_tag[phys],.i = gb->col_i[phys],.f = gb->col_f[phys]};
	return true;
}

uint16
sift_tbl_f2_prune_rows(const SiftTblF2Prune *p, SiftF2GranuleBuf *gb, uint64 *sel)
{
	uint16		left = 0;

	for (int k = 0; k < p->npreds; k++)
	{
		const SiftColPred *pr = &p->preds[k];
		ColView		v;

		if (attr_view(gb, pr, &v))
			sift_f2_pred_refuse(&gb->store->schema->cols[pr->col], pr, &p->psets[k], &v, gb->nrows, sel);
	}
	for (int w = 0; w * 64 < gb->nrows; w++)
		left += (uint16) sift_pc64(sel[w]);
	return left;
}

static void
plan_keys(Relation rel, SiftTblF2Prune *p)
{
	SiftF2Store *store = sift_f2_store_open(rel);

	p->f = sift_f2_store_rel(store);
	if (sift_f2_key_set(rel, &p->f, p->preds, p->npreds, &p->keys))
		sift_f2_key_plan(&p->f, store->schema->cols, p->preds, p->npreds, &p->keys, &p->plan);
}

/* The predicates of the quals of the scan the store decides, in the statement's memory; NULL when none */
static SiftTblF2Prune *
prune_of(Relation rel, const List *qual)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(RelationGetRelid(rel), true);
	SiftStoreSchema t;
	List	   *quals = NIL;
	SiftStoreQuals q;
	SiftTblF2Prune *p;

	if (ops == NULL || !ops->schema(RelationGetRelid(rel), true, &t))
		return NULL;
	foreach_ptr(Expr, clause, qual)
	{
		Expr	   *e;

		if (!agg_node_alone((Node *) clause) || agg_node_may_raise((Node *) clause))
			break;
		e = sift_store_table_qual(&t, clause);

		if (e != NULL)
			quals = lappend(quals, e);
	}
	if (quals == NIL)
		return NULL;
	sift_f2_store_compile_quals(rel, sift_f2_store_open(rel), quals, NIL, CurrentMemoryContext, &q);
	if (!q.possible || q.npreds == 0)
		return NULL;
	p = palloc(sizeof(SiftTblF2Prune));
	*p = (SiftTblF2Prune) {.preds = q.preds,.psets = sift_f2_pred_sets_new(CurrentMemoryContext, q.npreds),.npreds = q.npreds,.attnum_bloom = sift_cd_att_bit(SIFT_CD_ATT_TID_REMAP)};
	for (int i = 0; i < q.nkeys; i++)
		p->attnum_bloom |= sift_cd_att_bit(q.keys[i].sk_attno);
	plan_keys(rel, p);
	return p;
}

typedef struct ParPruneHook
{
	dlist_node	node;
	PlanState  *ps;
	const SiftTblF2Prune *prune;
	ExecProcNodeMtd orig;
	bool		is_real;
	bool		linked;
	MemoryContextCallback cb;
} ParPruneHook;

typedef struct ParEstItem
{
	dlist_node	node;
	Oid			relid;
	const SiftTblF2Prune *prune;
} ParEstItem;

static dlist_head par_seqscans = DLIST_STATIC_INIT(par_seqscans);
static dlist_head par_gathers = DLIST_STATIC_INIT(par_gathers);
static dlist_head *par_est_queue;

static void
par_hook_gone(void *arg)
{
	ParPruneHook *h = arg;

	if (h->linked)
	{
		dlist_delete(&h->node);
		h->linked = false;
	}
}

static void
wrap_exec_node(dlist_head *head, PlanState *ps, const SiftTblF2Prune *prune, ExecProcNodeMtd shim)
{
	ParPruneHook *h = palloc(sizeof(*h));

	h->ps = ps;
	h->prune = prune;
	h->linked = true;
	if (ps->ExecProcNodeReal != NULL)
	{
		h->is_real = true;
		h->orig = ps->ExecProcNodeReal;
		ps->ExecProcNodeReal = shim;
	}
	else
	{
		h->is_real = false;
		h->orig = ps->ExecProcNode;
		ps->ExecProcNode = shim;
	}
	dlist_push_tail(head, &h->node);
	h->cb = (MemoryContextCallback) {.func = par_hook_gone,.arg = h};
	MemoryContextRegisterResetCallback(CurrentMemoryContext, &h->cb);
}

static ParPruneHook *
find_hook(dlist_head *head, const PlanState *ps)
{
	dlist_iter	it;

	dlist_foreach(it, head)
	{
		ParPruneHook *h = dlist_container(ParPruneHook, node, it.cur);

		if (h->ps == ps)
			return h;
	}
	return NULL;
}

static ParPruneHook *
take_hook(dlist_head *head, PlanState *ps, ExecProcNodeMtd shim)
{
	ParPruneHook *h = find_hook(head, ps);

	Assert(h != NULL);
	if (h->linked)
	{
		dlist_delete(&h->node);
		h->linked = false;
	}
	if (h->is_real)
	{
		if (ps->ExecProcNodeReal == shim)
			ps->ExecProcNodeReal = h->orig;
		if (ps->ExecProcNode == shim)
			ps->ExecProcNode = h->orig;
	}
	else if (ps->ExecProcNode == shim)
		ps->ExecProcNode = h->orig;
	return h;
}

static TupleTableSlot *
par_seqscan_first(PlanState *ps)
{
	SeqScanState *node = (SeqScanState *) ps;
	ParPruneHook *h = take_hook(&par_seqscans, ps, par_seqscan_first);

	if (node->ss.ss_currentScanDesc == NULL)
		node->ss.ss_currentScanDesc = sift_table_beginscan(node->ss.ss_currentRelation, ps->state->es_snapshot, 0, NULL);
	sift_tbl_f2_scan_set_prune(node->ss.ss_currentScanDesc, h->prune);
	return h->orig(ps);
}

static bool
collect_par_scans(PlanState *ps, void *arg)
{
	dlist_head *q = arg;

	if (ps == NULL)
		return false;
	if (IsA(ps, SeqScanState) && ps->plan->parallel_aware)
	{
		SeqScanState *node = (SeqScanState *) ps;

		if (sift_tbl_is_table(node->ss.ss_currentRelation))
		{
			ParPruneHook *h = find_hook(&par_seqscans, ps);
			ParEstItem *item = palloc(sizeof(*item));

			item->relid = RelationGetRelid(node->ss.ss_currentRelation);
			item->prune = h != NULL ? h->prune : NULL;
			dlist_push_tail(q, &item->node);
		}
	}
	return planstate_tree_walker(ps, collect_par_scans, q);
}

static TupleTableSlot *
par_gather_first(PlanState *ps)
{
	ParPruneHook *h = take_hook(&par_gathers, ps, par_gather_first);
	dlist_head	q = DLIST_STATIC_INIT(q);
	dlist_head *prev = par_est_queue;
	TupleTableSlot *slot = NULL;
	dlist_mutable_iter it;

	(void) collect_par_scans(ps->lefttree, &q);
	par_est_queue = &q;
	PG_TRY();
	{
		slot = h->orig(ps);
	}
	PG_FINALLY();
	{
		par_est_queue = prev;
		dlist_foreach_modify(it, &q)
		{
			ParEstItem *item = dlist_container(ParEstItem, node, it.cur);

			dlist_delete(&item->node);
			pfree(item);
		}
	}
	PG_END_TRY();
	return slot;
}

const SiftTblF2Prune *
sift_tbl_f2_prune_take_parallel(Oid relid)
{
	dlist_mutable_iter it;

	if (par_est_queue == NULL)
		return NULL;
	dlist_foreach_modify(it, par_est_queue)
	{
		ParEstItem *item = dlist_container(ParEstItem, node, it.cur);

		if (item->relid == relid)
		{
			const SiftTblF2Prune *p = item->prune;

			dlist_delete(&item->node);
			pfree(item);
			return p;
		}
	}
	return NULL;
}

static void
begin_pruned(SeqScanState *node, EState *estate)
{
	Relation	rel = node->ss.ss_currentRelation;
	SiftTblF2Prune *p;

	if (node->ss.ps.plan->qual == NIL || node->ss.ss_currentScanDesc != NULL || !sift_tbl_is_table(rel) ||
		sift_meta_resolve_major(rel) != SIFT_FORMAT2_MAJOR || (p = prune_of(rel, node->ss.ps.plan->qual)) == NULL)
		return;
	if (node->ss.ps.plan->parallel_aware)
	{
		wrap_exec_node(&par_seqscans, &node->ss.ps, p, par_seqscan_first);
		return;
	}
	node->ss.ss_currentScanDesc = sift_table_beginscan(rel, estate->es_snapshot, 0, NULL);
	sift_tbl_f2_scan_set_prune(node->ss.ss_currentScanDesc, p);
}

static bool
begin_pruned_scans(PlanState *ps, void *estate)
{
	if (ps == NULL)
		return false;
	if (IsA(ps, SeqScanState))
		begin_pruned((SeqScanState *) ps, estate);
	/* PG's IndexOnlyNext checks VM_ALL_VISIBLE before taking its page predicate lock, so lock the relation before execution starts. */
	else if (IsA(ps, IndexOnlyScanState) && IsolationIsSerializable())
	{
		Relation	rel = ((IndexOnlyScanState *) ps)->ss.ss_currentRelation;
		Snapshot	snap = ((EState *) estate)->es_snapshot;

		if (snap != NULL && sift_tbl_is_table(rel) && sift_meta_resolve_major(rel) == SIFT_FORMAT2_MAJOR)
			PredicateLockRelation(rel, snap);
	}
	else if ((IsA(ps, GatherState) || IsA(ps, GatherMergeState)) && !IsParallelWorker() && ps->lefttree != NULL)
		wrap_exec_node(&par_gathers, ps, NULL, par_gather_first);
	return planstate_tree_walker(ps, begin_pruned_scans, estate);
}

static void
prune_executor_start(QueryDesc *qd, int eflags)
{
	if (prev_executor_start)
		prev_executor_start(qd, eflags);
	else
		standard_ExecutorStart(qd, eflags);
	if (!(eflags & EXEC_FLAG_EXPLAIN_ONLY) && sift_db_has_extension())
	{
		MemoryContext old = MemoryContextSwitchTo(qd->estate->es_query_cxt);

		(void) begin_pruned_scans(qd->planstate, qd->estate);
		MemoryContextSwitchTo(old);
	}
}

void
sift_tbl_f2_prune_init(void)
{
	prev_executor_start = ExecutorStart_hook;
	ExecutorStart_hook = prune_executor_start;
}
