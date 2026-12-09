/*
 * agg/fuse/fuse.c - the cohorts of SiftAggFuse (agg/fuse/fuse.h).
 */
/* check-memory: allow-allocs the registry follows the arms of one statement, a few */
#include "postgres.h"

#include "commands/explain.h"
#include "common/hashfn.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "nodes/plannodes.h"
#include "utils/hsearch.h"

#include "agg/engine.h"
#include "agg/fuse/keys.h"
#include "agg/plan_id.h"
#include "agg/scope/route.h"
#include "agg/two/two.h"
#include "agg/vec.h"

/* ---- the unions ---- */

static bool
sift_agg_fuse_union_keys(const SiftScanSpans *a, const SiftScanSpans *b, SiftScanSpans *out)
{
	int			i = 0,
				j = 0;

	*out = (SiftScanSpans) {0};
	if (a->n == 0 || b->n == 0)
		return true;
	while (i < a->n || j < b->n)
	{
		const SiftScanSpan *next = j == b->n || (i < a->n && a->span[i].lo <= b->span[j].lo) ? &a->span[i++] : &b->span[j++];
		SiftScanSpan *last = out->n > 0 ? &out->span[out->n - 1] : NULL;

		if (last != NULL && next->lo <= last->hi)
			last->hi = Max(last->hi, next->hi);
		else if (out->n < SIFT_FUSE_MAX_SPANS)
			out->span[out->n++] = *next;
		else
			return false;
	}
	return true;
}

static bool
sift_agg_fuse_union_time(const SiftF2TimeWin *a, const SiftF2TimeWin *b, SiftF2TimeWin *out)
{
	*out = (SiftF2TimeWin) {0};
	for (int s = 0; s < SIFT_SCAN_TIME_COLS; s++)
	{
		double		wa,
					wb,
					wu;

		if (!a->use[s] || !b->use[s])
			continue;
		out->use[s] = true;
		out->lo[s] = Min(a->lo[s], b->lo[s]);
		out->hi[s] = Max(a->hi[s], b->hi[s]);
		wa = (double) a->hi[s] - (double) a->lo[s] + 1.0;
		wb = (double) b->hi[s] - (double) b->lo[s] + 1.0;
		wu = (double) out->hi[s] - (double) out->lo[s] + 1.0;
		if (wu > 1.25 * (wa + wb))
			return false;
	}
	return true;
}

/* ---- partition cohort matching ---- */

uint64
sift_agg_fuse_parts_sig(const SiftAggSpec *spec, int nsources)
{
	uint64		sig = 0;

	for (int k = 0; k < nsources; k++)
	{
		uint64		item[2] = {(uint64) sift_agg_spec_part_oid(spec, k), (uint64) sift_agg_spec_part_is_table(spec, k)};

		sig ^= DatumGetUInt64(hash_any_extended((const unsigned char *) item, sizeof(item), (uint64) k + 1));
	}
	return sig;
}

bool
sift_agg_fuse_same_parts(const SiftAggSpec *a, int na, const SiftAggSpec *b, int nb)
{
	if (na != nb)
		return false;
	for (int k = 0; k < na; k++)
		if (sift_agg_spec_part_oid(a, k) != sift_agg_spec_part_oid(b, k) ||
			sift_agg_spec_part_is_table(a, k) != sift_agg_spec_part_is_table(b, k))
			return false;
	return true;
}

static SiftAggFuseRunScope *active_runs;

bool
sift_agg_fuse_run_active(void)
{
	return active_runs != NULL;
}

void
sift_agg_fuse_run_enter(SiftAggFuseRunScope *scope, const EState *estate, bool bounded)
{
	scope->prev = active_runs;
	scope->estate = estate;
	scope->bounded = bounded;
	active_runs = scope;
}

void
sift_agg_fuse_run_leave(const SiftAggFuseRunScope *scope)
{
	active_runs = scope->prev;
}

bool
sift_agg_fuse_run_bounded(const EState *estate)
{
	for (const SiftAggFuseRunScope *s = active_runs; s != NULL; s = s->prev)
		if (s->estate == estate)
			return s->bounded;
	return false;
}

/* ---- the registry ---- */

typedef struct RegEntry
{
	struct RegEntry *next;
	EState	   *estate;
	SiftAggFuseReg reg;
	MemoryContextCallback cb;
} RegEntry;

static RegEntry *regs;

static void
reg_gone(void *arg)
{
	RegEntry  **pp = &regs;

	for (; *pp != NULL; pp = &(*pp)->next)
		if (*pp == (RegEntry *) arg)
		{
			*pp = (*pp)->next;
			return;
		}
}

static RegEntry *
find_reg(EState *estate)
{
	for (RegEntry *e = regs; e != NULL; e = e->next)
		if (e->estate == estate)
			return e;
	return NULL;
}

SiftAggFuseReg *
sift_agg_fuse_reg(EState *estate)
{
	RegEntry   *e = find_reg(estate);

	if (e != NULL)
		return &e->reg;
	e = MemoryContextAllocZero(estate->es_query_cxt, sizeof(RegEntry));
	e->estate = estate;
	e->cb = (MemoryContextCallback) {.func = reg_gone,.arg = e};
	e->next = regs;
	regs = e;
	MemoryContextRegisterResetCallback(estate->es_query_cxt, &e->cb);
	return &e->reg;
}

void
sift_agg_fuse_arm_add(EState *estate, SiftAggFuseArm *arm)
{
	SiftAggFuseReg *r = sift_agg_fuse_reg(estate);
	MemoryContext old = MemoryContextSwitchTo(estate->es_query_cxt);

	r->arms = lappend(r->arms, arm);
	MemoryContextSwitchTo(old);
	arm->started = false;
	arm->detached = false;
	arm->cohort = NULL;
}

static bool
excluded(const SiftAggFuseArm *a)
{
	return a->param_exec || a->cube_served || a->dependency;
}

typedef struct FuseVisit
{
	PlanState  *ps;
	const PlanState *scope;
	bool		dependency;
} FuseVisit;

typedef struct FuseDependencies
{
	HTAB	   *visited;
	const PlanState *scope;
	bool		nested;
} FuseDependencies;

static bool
visit_dependencies(PlanState *ps, FuseDependencies *walk)
{
	FuseDependencies children = *walk;
	bool		found;
	FuseVisit  *visit = hash_search(walk->visited, &ps, HASH_ENTER, &found);

	if (found && (visit->dependency || (!walk->nested && visit->scope == walk->scope)))
		return false;
	children.nested |= found;
	visit->scope = children.scope;
	visit->dependency = children.nested;
	check_stack_depth();
	if (IsA(ps->plan, CustomScan))
	{
		const CustomScan *cs = (const CustomScan *) ps->plan;

		if (cs->methods == &sift_agg_two_plan_methods)
		{
			FuseDependencies inputs = children;

			inputs.scope = ps;
			foreach_ptr(PlanState, input, sift_agg_two_input_states((const CustomScanState *) ps))
				visit_dependencies(input, &inputs);
		}
		children.nested |= sift_is_agg_scan(cs);
	}
	/* The CTE can also be reached outside the aggregate through an initPlan. */
	if (IsA(ps, CteScanState))
	{
		FuseDependencies producer = children;

		producer.nested |= children.scope != NULL;
		visit_dependencies(((CteScanState *) ps)->cteplanstate, &producer);
	}
	return planstate_tree_walker(ps, visit_dependencies, &children);
}

void
sift_agg_fuse_dependencies(EState *estate, PlanState *root)
{
	const RegEntry *e = find_reg(estate);
	HASHCTL		ctl = {.keysize = sizeof(PlanState *),.entrysize = sizeof(FuseVisit),.hcxt = estate->es_query_cxt};
	FuseDependencies walk = {0};

	if (e == NULL || list_length(e->reg.arms) < 2)
		return;
	walk.visited = hash_create("sift fuse plan dependencies", 32, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	visit_dependencies(root, &walk);
	foreach_ptr(SiftAggFuseArm, arm, e->reg.arms)
	{
		PlanState  *ps = arm->owner;
		const FuseVisit *visit = hash_search(walk.visited, &ps, HASH_FIND, NULL);

		arm->dependency = visit != NULL && visit->dependency;
	}
	hash_destroy(walk.visited);
}

static bool
same_route(const SiftAggSpec *a, const SiftAggSpec *b)
{
	if (a->marker != NULL || b->marker != NULL || (a->route == NULL) != (b->route == NULL))
		return false;
	return a->route == NULL ||
		(a->route->summary_oid == b->route->summary_oid &&
		 a->route->ord == b->route->ord && a->route->once == b->route->once && equal(a->route->keys, b->route->keys));
}

static bool
may_join(const SiftAggFuseArm *lead, const SiftAggFuseArm *b, bool cursor_exec)
{
	return b != lead && !b->started && !b->detached && !excluded(b) && b->parallel == lead->parallel &&
		!(cursor_exec && b->raise_mask != 0) && b->indexoid == lead->indexoid &&
		b->is_table == lead->is_table && b->nparts == lead->nparts && b->parts_sig == lead->parts_sig &&
		b->snap == lead->snap && b->ordered == lead->ordered && b->unnest == lead->unnest &&
		same_route(lead->spec, b->spec) && equal(b->jsonqual, lead->jsonqual);
}

SiftAggFuseCohort *
sift_agg_fuse_lead(EState *estate, SiftAggFuseArm *arm, bool shared_keys_only, bool explain_only)
{
	SiftAggFuseReg *r = sift_agg_fuse_reg(estate);
	const bool	cursor_exec = sift_agg_fuse_cursor_exec(estate, 0) || sift_agg_fuse_run_bounded(estate);
	SiftAggFuseCohort *c;

	if (arm->started || arm->detached || explain_only || excluded(arm) ||
		(cursor_exec && arm->raise_mask != 0))
	{
		arm->started = true;
		return NULL;
	}
	c = MemoryContextAllocZero(estate->es_query_cxt, offsetof(SiftAggFuseCohort, arms) + list_length(r->arms) * sizeof(*c->arms));
	c->arms[c->narms++] = arm;
	c->same_keys = true;
	c->union_keys = arm->key_set;
	c->union_time = arm->time_win;
	foreach_ptr(SiftAggFuseArm, b, r->arms)
	{
		SiftScanSpans keys;
		SiftF2TimeWin time;
		const bool	different = b->scan_sig != arm->scan_sig;

		if (!may_join(arm, b, cursor_exec))
			continue;
		if (different && !arm->unnest &&
			(shared_keys_only || (arm->may_union != NULL && !arm->may_union(arm, b)) ||
			 !sift_agg_fuse_union_keys(&c->union_keys, &b->key_set, &keys) ||
			 !sift_agg_fuse_union_time(&c->union_time, &b->time_win, &time)))
			continue;
		c->arms[c->narms++] = b;
		if (!arm->unnest && (!c->same_keys || different) && !sift_agg_fuse_gates_fit(c))
		{
			c->narms--;
			continue;
		}
		if (different && !arm->unnest)
		{
			c->union_keys = keys;
			c->union_time = time;
		}
		c->same_keys &= !different;
	}
	arm->started = true;
	if (c->narms == 1)
	{
		pfree(c);
		return NULL;
	}
	c = repalloc(c, offsetof(SiftAggFuseCohort, arms) + c->narms * sizeof(*c->arms));
	for (int i = 0; i < c->narms; i++)
	{
		c->arms[i]->started = true;
		c->arms[i]->cohort = c;
	}
	return c;
}

bool
sift_agg_fuse_keep(SiftAggFuseCohort *c, const Bitmapset *keep)
{
	int			n = 0;

	Assert(!c->ran);
	if (bms_membership(keep) != BMS_MULTIPLE)
		keep = NULL;
	for (int i = 0; i < c->narms; i++)
		if (bms_is_member(i, keep))
			c->arms[n++] = c->arms[i];
		else
		{
			c->arms[i]->cohort = NULL;
			c->arms[i]->detached = true;
		}
	if (n == 0)
		pfree(c);
	else
		c->narms = n;
	return n != 0;
}

void
sift_agg_fuse_detach(SiftAggFuseArm *arm)
{
	if (!arm->started)
		arm->detached = true;
}

void
sift_agg_fuse_explain(const SiftAggFuseArm *arm, ExplainState *es)
{
	const SiftAggFuseCohort *c = arm->cohort;

	if (c == NULL)
		return;
	ExplainPropertyInteger("Aggregates Sharing Scan", NULL, c->narms, es);
	ExplainPropertyText("Shared Scan Role", c->arms[0] == arm ? "Producer" : "Consumer", es);
	ExplainPropertyText("Shared Scan Keys", c->same_keys ? "Same keys" : "Union of keys", es);
	ExplainPropertyInteger("Shared Rows Checked For Visibility", NULL, (int64) c->rows_shared_vetted, es);
}

int
sift_agg_fuse_dispatch(SiftAggFuseCohort *c, const SiftAggFuseOps *ops, void *ctx, const uint64 *live, uint16 n_live)
{
	uint64		mask[SIFT_VEC_WORDS];
	int			consumed = 0;

	if (n_live == 0)
	{
		c->granules_pruned++;
		return 0;
	}
	c->granules_scanned++;
	c->rows_shared_vetted += n_live;
	for (int i = 0; i < c->narms; i++)
	{
		const uint16 n = ops->arm_mask(ctx, i, live, mask);

		if (n == 0)
			continue;
		ops->consume(ctx, i, mask, n);
		consumed++;
	}
	return consumed;
}
