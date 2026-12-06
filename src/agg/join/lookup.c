/*
 * agg/join/lookup.c - the rows of a RIGHT or FULL join's dimension that no fact row matched, and the conditions of a join that run on the pairs of a batch (agg/join/lookup.h).
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the tables */
#include "postgres.h"

#include "access/tupdesc.h"
#include "executor/instrument.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/relcache.h"
#include "utils/memutils.h"

#include "agg/datum.h"
#include "agg/join/lookup.h"
#include "agg/scan_src.h"
#include "core/compat.h"
#include "core/explain.h"
#include "core/memtrack.h"

void
sift_agg_lookup_mark(const SiftStarDim *d, const uint32 *dim_row, uint32 n)
{
	for (uint32 i = 0; i < n; i++)
		if (dim_row[i] != 0)
		{
			const uint32 row = dim_row[i] - 1;
			uint64     *word = &d->matched[row >> 6];
			const uint64 bit = UINT64CONST(1) << (row & 63);

			if (!d->shared_matches)
				*word |= bit;
			else if (!(__atomic_load_n(word, __ATOMIC_RELAXED) & bit))
				__atomic_fetch_or(word, bit, __ATOMIC_RELAXED);
		}
}

uint32
sift_agg_lookup_unmatched(const SiftStarDim *d, uint32 *next, uint32 *dim_row, uint32 cap)
{
	uint32		n = 0;

	for (; *next < d->nrows && n < cap; (*next)++)
		if (!((d->matched[*next >> 6] >> (*next & 63)) & 1))
			dim_row[n++] = *next + 1;
	return n;
}

/* a list of conditions as one test, with the columns it reads (0-based) */
typedef struct ResidQual
{
	ExprState  *qual;
	Bitmapset  *used;
} ResidQual;

struct SiftAggResid
{
	int			ncols;
	const SiftAggCol *col;
	EState	   *estate;
	ExprContext *econtext;
	List	   *quals[1 + SIFT_STAR_MAX_DIMS];	/* [0] the conditions of the join, [1 + d] those of the ON clause of dimension d */
	ResidQual	all[1 + SIFT_STAR_MAX_DIMS];	/* all of them; qual NULL for none */
	ResidQual  *head[1 + SIFT_STAR_MAX_DIMS];	/* [n - 1] the first n of them, made when first asked */
	TupleTableSlot *slot;
};

static Bitmapset *
columns_of(List *quals)
{
	Bitmapset  *vars = NULL,
			   *cols = NULL;
	int			a = -1;

	pull_varattnos((Node *) quals, 1, &vars);
	while ((a = bms_next_member(vars, a)) >= 0)
		cols = bms_add_member(cols, a + FirstLowInvalidHeapAttributeNumber - 1);
	return cols;
}

static ResidQual
resid_qual(EState *estate, List *quals)
{
	return (ResidQual) {.qual = ExecPrepareQual(quals, estate),.used = columns_of(quals)};
}

bool
sift_agg_resid_has(const SiftAggResid *r, int dim)
{
	return r != NULL && r->all[1 + dim].qual != NULL;
}

SiftAggResid *
sift_agg_resid_new(MemoryContext cx, const SiftAggExt *x)
{
	SiftAggResid *r;
	MemoryContext old;
	TupleDesc	desc;
	bool		any = x != NULL && x->resid != NIL;

	for (int d = 0; x != NULL && d < x->ndims; d++)
		any |= x->on[d] != NIL;
	if (!any)
		return NULL;
	r = MemoryContextAllocZero(cx, sizeof(SiftAggResid));
	r->ncols = x->nrcol;
	r->col = x->rcol;
	old = MemoryContextSwitchTo(cx);
	r->estate = CreateExecutorState();
	MemoryContextSwitchTo(r->estate->es_query_cxt);
	r->quals[0] = x->resid;
	for (int d = 0; d < x->ndims; d++)
		r->quals[1 + d] = x->on[d];
	for (int i = 0; i <= x->ndims; i++)
		if (r->quals[i] != NIL)
			r->all[i] = resid_qual(r->estate, r->quals[i]);
	r->econtext = CreateExprContext(r->estate);
	desc = CreateTemplateTupleDesc(r->ncols);
	for (int i = 0; i < r->ncols; i++)
		TupleDescInitEntry(desc, i + 1, NULL, r->col[i].typid, -1, 0);
	sift_tupdesc_finalize(desc);
	r->slot = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	r->econtext->ecxt_scantuple = r->slot;
	MemoryContextSwitchTo(old);
	return r;
}

void
sift_agg_resid_free(SiftAggResid *r)
{
	if (r == NULL)
		return;
	ExecDropSingleTupleTableSlot(r->slot);
	FreeExecutorState(r->estate);
}

static void
resid_filter(SiftAggResid *r, const ResidQual *q, const SiftVec *const *cols, SiftBatchSel *bs)
{
	for (uint32 w = 0; w < (uint32) ((bs->n_raw + 63) / 64); w++)
		for (uint64 bits = bs->mask[w]; bits != 0; bits &= bits - 1)
		{
			const uint32 row = w * 64 + (uint32) __builtin_ctzll(bits);
			MemoryContext old;
			bool		keep;
			int			i = -1;

			ResetExprContext(r->econtext);
			old = MemoryContextSwitchTo(r->econtext->ecxt_per_tuple_memory);
			ExecClearTuple(r->slot);
			memset(r->slot->tts_isnull, true, r->ncols * sizeof(bool));
			while ((i = bms_next_member(q->used, i)) >= 0)
			{
				r->slot->tts_values[i] = sift_agg_vec_datum(cols[i], (uint16) row, r->col[i].typid, r->col[i].scale, &r->slot->tts_isnull[i]);
			}
			ExecStoreVirtualTuple(r->slot);
			keep = ExecQual(q->qual, r->econtext);
			MemoryContextSwitchTo(old);
			if (!keep)
				bs->mask[w] &= ~(UINT64CONST(1) << (row & 63));
		}
}

void
sift_agg_resid_filter(SiftAggResid *r, int dim, const SiftVec *const *cols, SiftBatchSel *bs)
{
	resid_filter(r, &r->all[1 + dim], cols, bs);
}

void
sift_agg_resid_filter_head(SiftAggResid *r, int dim, int n, const SiftVec *const *cols, SiftBatchSel *bs)
{
	ResidQual **head = &r->head[1 + dim];

	if (n == 0)
		return;
	if (*head == NULL)
		*head = MemoryContextAllocZero(r->estate->es_query_cxt, list_length(r->quals[1 + dim]) * sizeof(ResidQual));
	if ((*head)[n - 1].qual == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(r->estate->es_query_cxt);

		(*head)[n - 1] = resid_qual(r->estate, list_copy_head(r->quals[1 + dim], n));
		MemoryContextSwitchTo(old);
	}
	resid_filter(r, &(*head)[n - 1], cols, bs);
}

/* ---- the tables of the dimensions of the statement ---- */

struct SiftAggSharedDim
{
	const EState *estate;
	Oid			relid;
	SiftStarShape shape;
	List	   *key;			/* the expressions of the keys and payload columns and the conditions of the scan, with the relation numbered 1: what makes two tables the same */
	List	   *pay;
	List	   *qual;
	bool		ready;
	SiftStarDim dim;
	MemoryContext cx;
	MemoryContextCallback forget;
	SiftAggSharedDim *next;
};

static SiftAggSharedDim *shared_dims;

static void
shared_dim_forget(void *arg)
{
	for (SiftAggSharedDim **at = &shared_dims; *at != NULL; at = &(*at)->next)
		if (*at == arg)
		{
			*at = ((SiftAggSharedDim *) arg)->next;
			return;
		}
}

typedef struct Renumber
{
	Index		scanrelid;
	bool		same;			/* nothing that differs from one node to the next: a Var of another relation, a parameter, a sub-plan */
} Renumber;

/* the Vars of the scan as the relation 1's, so that the same scan of two nodes (other range table entries) is equal */
static Node *
renumber(Node *n, Renumber *c)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		c->same &= v->varno == c->scanrelid;
		v->varno = v->varnosyn = 1;
		return (Node *) v;
	}
	c->same &= !IsA(n, Param) && !IsA(n, SubPlan) && !IsA(n, AlternativeSubPlan);
	return expression_tree_mutator(n, renumber, c);
}

/* the conditions that choose the rows of a scan of the table: those of a sequential scan, and the index conditions and the predicate of a partial index of an index scan */
static bool
scan_conditions(const PlanState *ps, Renumber *rn, List **qual)
{
	List	   *conds;
	List	   *pred;

	if (IsA(ps->plan, IndexOnlyScan) || !sift_agg_plan_scan_quals(ps, &conds, &pred))
		return false;
	*qual = list_concat_copy((List *) renumber((Node *) conds, rn), pred);
	return true;
}

static List *
plan_columns(const List *tlist, const AttrNumber *col, int n, Renumber *rn)
{
	List	   *out = NIL;

	for (int i = 0; i < n; i++)
		out = lappend(out, renumber((Node *) ((TargetEntry *) list_nth(tlist, col[i] - 1))->expr, rn));
	return out;
}

/* the same rows of the same keys, whatever the join does with them: a range join holds periods, an equi join keys */
static bool
keys_equal(const SiftAggSharedDim *e, const SiftStarShape *sh, const List *key)
{
	if (sift_star_period(e->shape.mode) != sift_star_period(sh->mode) || e->shape.nkeys != sh->nkeys || e->shape.null_safe != sh->null_safe ||
		e->shape.date_to_ts_mask != sh->date_to_ts_mask || e->shape.dim_date_to_ts_mask != sh->dim_date_to_ts_mask ||
		e->shape.budget != sh->budget || !equal(e->key, key))
		return false;
	for (int k = 0; k < sh->nkeys; k++)
		if (e->shape.kcls[k] != sh->kcls[k])
			return false;
	return true;
}

/* where the table holds each payload column the node reads: false when it lacks one */
static bool
pay_found(const SiftAggSharedDim *e, const SiftStarShape *sh, const List *pay, int *pay_of)
{
	for (int c = 0; c < sh->npay; c++)
	{
		pay_of[c] = -1;
		for (int j = 0; j < e->shape.npay && pay_of[c] < 0; j++)
			if (e->shape.pcls[j] == sh->pcls[c] && e->shape.pwidth[j] == sh->pwidth[c] && equal(list_nth(e->pay, j), list_nth(pay, c)))
				pay_of[c] = j;
		if (pay_of[c] < 0)
			return false;
	}
	return true;
}

SiftAggSharedDim *
sift_agg_shared_dim_open(const PlanState *ps, const SiftAggXDim *xd, const SiftStarShape *sh, SiftStarDim *dim, bool *hit)
{
	const Scan *scan = (const Scan *) ps->plan;
	EState	   *estate = ps->state;
	Renumber	rn = {.scanrelid = scan->scanrelid,.same = true};
	MemoryContext cx,
				old;
	SiftAggSharedDim *h;
	List	   *key,
			   *pay,
			   *qual;
	Oid			relid;
	int			pay_of[SIFT_STAR_MAX_PAY];

	*hit = false;
	if (sift_star_preserves_dim(sh->mode) || ps->plan->initPlan != NIL || !scan_conditions(ps, &rn, &qual))
		return NULL;
	key = plan_columns(ps->plan->targetlist, xd->kcol, xd->nkeys, &rn);
	pay = plan_columns(ps->plan->targetlist, xd->pcol, xd->npay, &rn);
	relid = exec_rt_fetch(scan->scanrelid, estate)->relid;
	if (!rn.same || !OidIsValid(relid) || contain_volatile_functions((Node *) list_make3(qual, key, pay)))
		return NULL;
	for (SiftAggSharedDim *e = shared_dims; e != NULL; e = e->next)
		if (e->ready && e->estate == estate && e->relid == relid && equal(e->qual, qual) && keys_equal(e, sh, key) && pay_found(e, sh, pay, pay_of))
		{
			sift_star_dim_view(dim, &e->dim, sh, pay_of);
			*hit = true;
			return NULL;
		}
	cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg shared dimension");
	h = MemoryContextAllocZero(cx, sizeof(SiftAggSharedDim));
	h->estate = estate;
	h->relid = relid;
	h->shape = *sh;
	h->cx = cx;
	old = MemoryContextSwitchTo(cx);
	h->key = copyObject(key);
	h->pay = copyObject(pay);
	h->qual = copyObject(qual);
	MemoryContextSwitchTo(old);
	h->forget = (MemoryContextCallback) {.func = shared_dim_forget,.arg = h};
	MemoryContextRegisterResetCallback(cx, &h->forget);
	h->next = shared_dims;
	shared_dims = h;
	return h;
}

MemoryContext
sift_agg_shared_dim_cx(const SiftAggSharedDim *h)
{
	return h->cx;
}

void
sift_agg_shared_dim_publish(SiftAggSharedDim *h, const SiftStarDim *dim)
{
	h->dim = *dim;
	h->ready = true;
}

void
sift_agg_shared_dim_abort(SiftAggSharedDim *h)
{
	MemoryContextDelete(h->cx);
}

typedef struct LookupReads
{
	double		read;
	double		loaded;
	double		index_scans;
} LookupReads;

static bool
lookup_reads(PlanState *ps, LookupReads *r)
{
	const Plan *plan = ps->plan;
	SiftNodeInstr *in = ps->instrument;

	if (in != NULL)
	{
		InstrEndLoop(in);
		if (IsA(plan, SeqScan) || IsA(plan, IndexScan) || IsA(plan, IndexOnlyScan) || IsA(plan, BitmapHeapScan))
		{
			r->read += in->ntuples + in->nfiltered1 + in->nfiltered2;
			r->loaded += in->ntuples;
		}
		if (IsA(plan, IndexScan) || IsA(plan, IndexOnlyScan) || IsA(plan, BitmapIndexScan))
			r->index_scans += in->nloops;
	}
	return planstate_tree_walker(ps, lookup_reads, r);
}

void
sift_agg_explain_lookup_reads(List *dims, ExplainState *es)
{
	LookupReads r = {0};
	SiftExplainLine ln;

	if (!es->analyze)
		return;
	foreach_ptr(PlanState, ps, dims)
		lookup_reads(ps, &r);
	sift_explain_begin(&ln, es, "Lookup");
	sift_explain_int(&ln, "Lookup Rows Read", NULL, "rows read", (int64) r.read, SIFT_XI_KEEP);
	sift_explain_int(&ln, "Lookup Rows Loaded", NULL, "rows loaded", (int64) r.loaded, SIFT_XI_KEEP);
	sift_explain_int(&ln, "Lookup Index Scans", NULL, "index scans", (int64) r.index_scans, SIFT_XI_OPT);
	sift_explain_end(&ln);
}
