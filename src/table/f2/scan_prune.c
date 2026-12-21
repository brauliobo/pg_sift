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
#include "core/cache_slot.h"

#include "access/stratnum.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "lib/ilist.h"
#include "nodes/execnodes.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "storage/predicate.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "agg/safety.h"
#include "col/f2/f2.h"
#include "col/f2/key_sig.h"
#include "col/f2/marks.h"
#include "col/f2/slab_view.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/pred/pred.h"
#include "col/f2/store/schema.h"
#include "col/f2/store/scan.h"
#include "col/granule/filter.h"
#include "col/granule/granule.h"
#include "col/skip/skip.h"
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
	SiftF2TimeWin tw;
	SiftKeyPlan plan;
	uint64		attnum_bloom;	/* of the attributes of the quals, and of the TID remaps: a column delta with any of them leaves its granule to the rows */
	MemoryContext part_cxt;
	const SiftPart *part_cached;
	SiftDictPredCache **part_dict;
	SiftSkipReader *part_skip;
	SiftSkipQuery **part_sq;
	bool	   *part_miss;
};

static ExecutorStart_hook_type prev_executor_start;

static bool
key_pruning(const SiftTblF2Prune *p, bool has_col_delta, const SiftPartDesc *d)
{
	return p != NULL && (p->plan.state == SIFT_KEY_PLAN_RANGES || p->keys.n_in_vals > 0) && !has_col_delta && !sift_f2_slab_desc(d);
}

bool
sift_tbl_f2_prune_part(const SiftTblF2Prune *p, bool has_col_delta, const SiftPartDesc *d)
{
	return key_pruning(p, has_col_delta, d) && !sift_f2_part_overlaps(d, &p->keys);
}

bool
sift_tbl_f2_prune_slab(const SiftTblF2Prune *p, const SiftPartTailView *tv)
{
	const SiftF2KeySet *ks = p != NULL && (p->plan.state == SIFT_KEY_PLAN_RANGES || p->keys.n_in_vals > 0) ? &p->keys : NULL;

	return p != NULL && !sift_f2_l0_bounds_wanted(tv, ks, &p->tw, sift_f2_spec_key_sig(&p->f.spec));
}

int
sift_tbl_f2_prune_spans(const SiftTblF2Prune *p, Relation rel, SiftF2Store *store, const SiftPartitionEntry *e, bool has_col_delta, const SiftPartDesc *d, SiftF2Spans *spans)
{
	bool		prune = key_pruning(p, has_col_delta, d);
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

static void
prepare_part_dict(SiftTblF2Prune *p, Relation rel, const SiftF2Store *store, SiftF2PartPin *pin)
{
	const SiftF2ColMap *map = pin->col_map;
	MemoryContext old;

	if (p->part_cached == pin->part)
		return;
	if (p->part_cxt == NULL)
		p->part_cxt = AllocSetContextCreate(CurrentMemoryContext, "sift_tbl_f2_prune_part", ALLOCSET_SMALL_SIZES);
	else
		MemoryContextReset(p->part_cxt);
	old = MemoryContextSwitchTo(p->part_cxt);
	p->part_cached = pin->part;
	p->part_dict = palloc0(sizeof(SiftDictPredCache *) * p->npreds);
	p->part_sq = palloc0(sizeof(SiftSkipQuery *) * p->npreds);
	p->part_miss = palloc0(sizeof(bool) * p->npreds);
	p->part_skip = sift_skip_open(rel, pin->part);
	for (int k = 0; k < p->npreds; k++)
	{
		const SiftColPred *pr = &p->preds[k];
		const int	leaf = pr->col;
		const int	phys = sift_cmap_direct_col(map, leaf);
		const SiftColDef *def = &store->schema->cols[leaf];
		const SiftPartDict *dict;

		if (phys < 0 || store->kinds[leaf] != SIFT_CELL_STR || SIFT_COLOP_IS_EXT(pr->op) || sift_f2_undecided(def, pr))
			continue;
		dict = sift_part_dict_load(rel, pin->part, phys, SIFT_DICT_KIND_STR);
		if (dict != NULL)
		{
			SiftDictPredCache *dc = sift_dict_pred_prepare(pr, dict->n, dict->off, dict->bytes);

			p->part_dict[k] = dc;
			p->part_miss[k] = (dc != NULL && dc->n_matches + dc->n_maybe == 0);
		}
		if (p->part_skip != NULL)
			p->part_sq[k] = sift_skip_query(p->part_skip, def, pr, p->part_dict[k], &p->psets[k]);
	}
	MemoryContextSwitchTo(old);
}

static bool
dict_skip_exclude(const SiftTblF2Prune *p, Relation rel, const SiftF2Store *store, SiftF2PartPin *pin, uint32 g)
{
	const SiftF2ColMap *map = pin->col_map;
	int			nexc;
	const SiftVariantExcSummary *exc;

	prepare_part_dict((SiftTblF2Prune *) p, rel, store, pin);
	exc = sift_f2_pin_exc(rel, pin, &nexc);
	for (int k = 0; k < p->npreds; k++)
	{
		const SiftColPred *pr = &p->preds[k];
		const int	leaf = pr->col;
		const int	phys = sift_cmap_direct_col(map, leaf);

		if (phys < 0)
			continue;
		if (p->part_miss[k] && !sift_f2_exc_blocks_pred(rel, pin, pin->part, &store->schema->cols[leaf], pr, exc, nexc, g, phys))
			return true;
		if (p->part_sq[k] != NULL)
		{
			const SiftZone *zones = sift_f2_pin_zones(rel, pin, phys);
			const bool	no_nulls = (zones != NULL && zones[g].nnull == 0);

			if (sift_skip_probe(rel, pin->part, p->part_skip, p->part_sq[k], g, no_nulls) == SIFT_SKIP_PRUNE)
				return true;
		}
	}
	return false;
}

bool
sift_tbl_f2_prune_granule(const SiftTblF2Prune *p, Relation rel, const SiftF2Store *store, SiftF2PartPin *pin, uint32 g, const SiftColDeltaGranMap *gm)
{
	if (gm != NULL && (gm->attnum_bloom & p->attnum_bloom) != 0)
		return false;
	return sift_f2_store_zones_exclude(rel, store, pin, p->preds, p->npreds, g, p->psets) ||
		dict_skip_exclude(p, rel, store, pin, g);
}

static bool
dict_str_view(SiftF2GranuleBuf *gb, int phys, ColView *v)
{
	uint32	   *codes;
	bool	   *nulls;
	uint8	   *tags;
	SiftGranuleDict *dict;

	if (gb->patch != NULL)
		return false;
	/* check-memory: allow bounded to one granule */
	codes = palloc(sizeof(uint32) * gb->nrows);
	nulls = palloc0(gb->nrows);
	tags = palloc(gb->nrows);
	dict = palloc(sizeof(SiftGranuleDict));
	if (!sift_granule_str_codes(&gb->view, phys, codes, nulls, dict))
	{
		pfree(codes);
		pfree(nulls);
		pfree(tags);
		pfree(dict);
		return false;
	}
	sift_granule_tags(&gb->view, phys, tags);
	for (int r = 0; r < gb->nrows; r++)
		if (tags[r] == SIFT_COLTAG_WIDE_BLOB)
		{
			pfree(codes);
			pfree(nulls);
			pfree(tags);
			pfree(dict);
			return false;
		}
	*v = (ColView) {.kind = SIFT_CELL_STR,.isnull = nulls,.tag = tags,.dcode = codes,.dict = dict};
	return true;
}

static bool
decoded_str_view(SiftF2GranuleBuf *gb, int phys, ColView *v)
{
	const uint8 *tags;
	const char **ss;
	uint32	   *lens;

	if (!gb->col_decoded[phys])
		sift_f2_gbuf_decode(gb, phys, SIFT_CELL_STR);
	tags = gb->col_tag[phys];
	if (tags != NULL)
		for (int r = 0; r < gb->nrows; r++)
			if (tags[r] == SIFT_COLTAG_WIDE_BLOB)
				return false;
	/* check-memory: allow bounded to one granule */
	ss = palloc(sizeof(char *) * gb->nrows);
	/* check-memory: allow bounded to one granule */
	lens = palloc(sizeof(uint32) * gb->nrows);
	for (int r = 0; r < gb->nrows; r++)
	{
		ss[r] = gb->col_s[phys][r].p;
		lens[r] = gb->col_s[phys][r].len;
	}
	*v = (ColView) {.kind = SIFT_CELL_STR,.isnull = gb->col_isnull[phys],.tag = tags,.s = ss,.slen = lens};
	return true;
}

/* The integer, float or string column of the granule that holds the attribute of a predicate as the slot reads it (sift_f2_slot_store), decoded; false for any other leaf, which the rows judge */
static bool
attr_view(SiftF2GranuleBuf *gb, const SiftColPred *pr, ColView *v, bool *owned)
{
	const SiftF2Store *store = gb->store;
	const SiftF2ColMap *map = gb->pin->col_map;
	const int	leaf = pr->col,
				attno = store->leaf_attno[leaf],
				phys = sift_cmap_direct_col(map, leaf);
	const SiftCellKind kind = store->kinds[leaf];

	*owned = false;
	if (store->att_first[attno] != leaf || phys < 0 ||
		(kind != SIFT_CELL_INT && kind != SIFT_CELL_F8 && kind != SIFT_CELL_STR) ||
		(map != NULL && map->phys_kind[leaf] != kind) ||
		sift_f2_pred_nleaves(store->schema->cols, pr) != 1)
		return false;
	if (kind == SIFT_CELL_STR)
	{
		if (dict_str_view(gb, phys, v) || decoded_str_view(gb, phys, v))
		{
			*owned = true;
			return true;
		}
		return false;
	}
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
		bool		owned;

		if (attr_view(gb, pr, &v, &owned))
		{
			sift_f2_pred_refuse(&gb->store->schema->cols[pr->col], pr, &p->psets[k], &v, gb->nrows, sel);
			if (owned)
			{
				if (v.dcode != NULL)
				{
					pfree((void *) v.dcode);
					pfree((void *) v.isnull);
					pfree((void *) v.tag);
					pfree((void *) v.dict);
				}
				else
				{
					pfree((void *) v.s);
					pfree((void *) v.slen);
				}
			}
		}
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

/* A text/varchar Var = Const equality qual for dictionary/skip pruning and pre-slot row filtering */
static Expr *
str_eq_qual(const SiftStoreSchema *t, Expr *clause)
{
	OpExpr	   *op,
			   *q;
	Node	   *l,
			   *r;
	AttrNumber	att;
	Oid			ltype,
				rtype;

	if (!IsA(clause, OpExpr))
		return NULL;
	op = (OpExpr *) clause;
	if (list_length(op->args) != 2)
		return NULL;
	q = copyObject(op);
	l = linitial(q->args);
	r = lsecond(q->args);
	if (!sift_store_commute_opexpr(q, &l, &r))
		return NULL;
	l = sift_strip_relabel(l);
	if (l == NULL || !IsA(l, Var) || ((Var *) l)->varlevelsup != 0 || !IsA(r, Const) || ((Const *) r)->constisnull)
		return NULL;
	att = ((Var *) l)->varattno;
	if (att <= 0 || att > t->natts || t->att_first[att] < 0)
		return NULL;
	ltype = exprType(l);
	rtype = ((Const *) r)->consttype;
	if ((ltype != TEXTOID && ltype != VARCHAROID) || (rtype != TEXTOID && rtype != VARCHAROID))
		return NULL;
	if (get_op_opfamily_strategy(q->opno, t->att_opfamily[att]) != BTEqualStrategyNumber)
		return NULL;
	linitial(q->args) = l;
	return (Expr *) q;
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
		if (e == NULL)
			e = str_eq_qual(&t, clause);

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
	(void) sift_f2_time_window(&p->f, p->preds, p->npreds, &p->tw);
	return p;
}

typedef struct ParPruneHook
{
	SiftRegistryLink link;
	PlanState  *ps;
	const SiftTblF2Prune *prune;
	ExecProcNodeMtd orig;
	bool		is_real;
	bool		linked;
	MemoryContextCallback cb;
} ParPruneHook;

static SiftRegistry par_seqscans;

static void
par_hook_gone(void *arg)
{
	ParPruneHook *h = arg;

	if (h->linked)
	{
		sift_registry_remove(&par_seqscans, &h->ps, &h->link);
		h->linked = false;
	}
}

static void
wrap_exec_node(PlanState *ps, const SiftTblF2Prune *prune, ExecProcNodeMtd shim)
{
	ParPruneHook *h = palloc(sizeof(*h));

	h->ps = ps;
	sift_registry_add(&par_seqscans, &ps, sizeof(ps), &h->link, h);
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
	h->cb = (MemoryContextCallback) {.func = par_hook_gone,.arg = h};
	MemoryContextRegisterResetCallback(CurrentMemoryContext, &h->cb);
}

static ParPruneHook *
take_hook(PlanState *ps, ExecProcNodeMtd shim)
{
	ParPruneHook *h = sift_registry_find(&par_seqscans, &ps);

	Assert(h != NULL);
	par_hook_gone(h);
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
	ParPruneHook *h = take_hook(ps, par_seqscan_first);

	if (node->ss.ss_currentScanDesc == NULL)
		node->ss.ss_currentScanDesc = sift_table_beginscan(node->ss.ss_currentRelation, ps->state->es_snapshot, 0, NULL);
	sift_tbl_f2_scan_set_prune(node->ss.ss_currentScanDesc, h->prune);
	return h->orig(ps);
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
		wrap_exec_node(&node->ss.ps, p, par_seqscan_first);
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
