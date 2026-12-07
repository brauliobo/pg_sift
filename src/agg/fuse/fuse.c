/*
 * agg/fuse/fuse.c - the cohorts of SiftAggFuse (agg/fuse/fuse.h).
 */
/* check-memory: allow-allocs the registry follows the arms of one statement, a few */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_type_d.h"
#include "commands/explain.h"
#include "common/hashfn.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "nodes/plannodes.h"
#include "optimizer/clauses.h"
#include "utils/fmgroids.h"

#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/expr/pg.h"
#include "agg/fuse/keys.h"
#include "agg/plan_id.h"
#include "agg/safety.h"
#include "agg/scan_src.h"
#include "agg/scope/route.h"
#include "agg/sort_raises.h"
#include "agg/vec.h"
#include "agg/vexpr.h"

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

static SiftAggFuseReg *
sift_agg_fuse_reg(EState *estate)
{
	RegEntry   *e;

	for (e = regs; e != NULL; e = e->next)
		if (e->estate == estate)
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
	return a->parallel || a->param_exec || a->cube_served;
}

static bool
holds_node(PlanState *ps, void *node)
{
	return ps == node || planstate_tree_walker(ps, holds_node, node);
}

/* One arm runs inside the plan of the other (a dimension, a sub-plan): the pass of the outer one needs the rows of the inner one first */
static bool
nested(const SiftAggFuseArm *a, const SiftAggFuseArm *b)
{
	return holds_node(a->owner, b->owner) || holds_node(b->owner, a->owner);
}

static bool
same_route(const SiftAggSpec *a, const SiftAggSpec *b)
{
	if (a->marker != NULL || b->marker != NULL || (a->route == NULL) != (b->route == NULL))
		return false;
	return a->route == NULL ||
		(a->route->ord == b->route->ord && a->route->once == b->route->once && equal(a->route->keys, b->route->keys));
}

static bool
may_join(const SiftAggFuseArm *lead, const SiftAggFuseArm *b)
{
	return b != lead && !b->started && !b->detached && !excluded(b) && b->indexoid == lead->indexoid &&
		b->is_table == lead->is_table && b->nparts == lead->nparts && b->parts_sig == lead->parts_sig &&
		b->snap == lead->snap && b->ordered == lead->ordered && b->unnest == lead->unnest &&
		same_route(lead->spec, b->spec) && equal(b->jsonqual, lead->jsonqual) && !nested(lead, b);
}

SiftAggFuseCohort *
sift_agg_fuse_lead(EState *estate, SiftAggFuseArm *arm, bool shared_keys_only, bool explain_only)
{
	SiftAggFuseReg *r = sift_agg_fuse_reg(estate);
	SiftAggFuseCohort *c;

	if (arm->started || arm->detached || explain_only || excluded(arm))
	{
		arm->started = true;
		return NULL;
	}
	c = MemoryContextAllocZero(estate->es_query_cxt, sizeof(SiftAggFuseCohort));
	c->arms[c->narms++] = arm;
	c->same_keys = true;
	c->union_keys = arm->key_set;
	c->union_time = arm->time_win;
	foreach_ptr(SiftAggFuseArm, b, r->arms)
	{
		SiftScanSpans keys;
		SiftF2TimeWin time;
		const bool	different = b->scan_sig != arm->scan_sig;

		if (c->narms >= SIFT_AGG_FUSE_MAX_ARMS)
			break;
		if (!may_join(arm, b))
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
	for (int i = 0; i < c->narms; i++)
	{
		c->arms[i]->started = true;
		c->arms[i]->cohort = c;
	}
	return c;
}

void
sift_agg_fuse_detach(SiftAggFuseArm *arm)
{
	SiftAggFuseCohort *c = arm->cohort;

	arm->detached = true;
	arm->cohort = NULL;
	if (c == NULL)
		return;
	for (int i = 0; i < c->narms; i++)
		if (c->arms[i] == arm)
		{
			memmove(&c->arms[i], &c->arms[i + 1], sizeof(SiftAggFuseArm *) * (c->narms - i - 1));
			c->narms--;
			break;
		}
	if (c->narms == 0)
		pfree(c);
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

static bool
safe_pct_directarg(const Aggref *a)
{
	const Const *c;
	double		v;

	if (list_length(a->aggdirectargs) != 1)
		return false;
	c = linitial(a->aggdirectargs);
	if (!IsA(c, Const) || c->constisnull || c->consttype != FLOAT8OID)
		return false;
	v = DatumGetFloat8(c->constvalue);
	return isfinite(v) && v >= 0.0 && v <= 1.0;
}

static bool
expr_may_raise(PlannerInfo *root, const Node *n)
{
	if (n == NULL)
		return false;
	return root != NULL ? agg_planned_expr_may_raise(root, unconstify(Node *, n)) :
		(agg_node_may_raise(unconstify(Node *, n)) || contain_subplans(unconstify(Node *, n)));
}

static bool
virtual_expr_may_raise_opt(PlannerInfo *root, const Node *n, bool ignore_bc_trunc)
{
	if (n == NULL)
		return false;
	return agg_planned_virtual_expr_may_raise_opt(root, unconstify(Node *, n), ignore_bc_trunc);
}

static bool
virtual_expr_may_raise(PlannerInfo *root, const Node *n)
{
	return virtual_expr_may_raise_opt(root, n, false);
}

static bool
test_quals_may_raise(PlannerInfo *root, const List *test_quals)
{
	foreach_ptr(List, tq, test_quals)
	{
		foreach_ptr(List, quals, (const List *) linitial(tq))
			foreach_ptr(Node, q, quals)
				if (virtual_expr_may_raise(root, IsA(q, List) ? linitial((List *) q) : q))
					return true;
		if (expr_may_raise(root, (const Node *) lsecond(tq)))
			return true;
		foreach_ptr(List, arms, (const List *) lthird(tq))
			foreach_ptr(Node, q, arms)
				if (virtual_expr_may_raise(root, IsA(q, List) ? linitial((List *) q) : q))
					return true;
	}
	return false;
}

static bool
gen_agg_raises(PlannerInfo *root, const Aggref *a, bool real_vars)
{
	if (real_vars ?
		(expr_may_raise(root, (const Node *) a->args) || expr_may_raise(root, (const Node *) a->aggdirectargs) ||
		 expr_may_raise(root, (const Node *) a->aggfilter)) :
		(virtual_expr_may_raise(root, (const Node *) a->args) || virtual_expr_may_raise(root, (const Node *) a->aggdirectargs) ||
		 virtual_expr_may_raise(root, (const Node *) a->aggfilter)) ||
		agg_sort_raises(a->aggorder, a->args) || agg_sort_raises(a->aggdistinct, a->args))
		return true;
	if (a->aggfnoid == F_STRING_AGG_TEXT_TEXT || a->aggfnoid == F_STRING_AGG_BYTEA_BYTEA)
		return false;
	if ((a->aggfnoid == F_PERCENTILE_CONT_FLOAT8_FLOAT8 || a->aggfnoid == F_PERCENTILE_DISC_FLOAT8_ANYELEMENT) &&
		a->aggkind == AGGKIND_ORDERED_SET && safe_pct_directarg(a))
		return false;
	return agg_aggref_raises(a);
}

static bool
spec_exprs_ok(PlannerInfo *root, const SiftAggSpec *spec, bool *date_range_raises)
{
	const SiftAggExt *x = spec->ext;
	const bool	use_written = root != NULL && spec->gen_written != NIL;

	if (date_range_raises != NULL)
		*date_range_raises = false;
	if (virtual_expr_may_raise(root, (const Node *) spec->vqual) || virtual_expr_may_raise(root, (const Node *) spec->filter) ||
		virtual_expr_may_raise(root, (const Node *) spec->indexqual) || spec->affine)
		return false;
	for (int b = 0; b < spec->nbins; b++)
	{
		if (spec->bin[b].status != SDB_OK)
			return false;
		if (date_range_raises != NULL)
			*date_range_raises = true;
	}
	for (int k = 0; k < spec->nderive; k++)
		if (spec->derive[k].kind == SVD_ARITH || spec->derive[k].kind == SVD_NUM_EXPR)
			return false;
	foreach_ptr(List, item, spec->pgexpr)
	{
		if (virtual_expr_may_raise_opt(root, linitial(item), true))
			return false;
		if (date_range_raises != NULL && virtual_expr_may_raise(root, linitial(item)))
			*date_range_raises = true;
	}
	foreach_node(Aggref, a, use_written ? spec->gen_written : spec->genref)
		if (gen_agg_raises(root, a, use_written))
			return false;
	if (x == NULL)
		return true;
	if (virtual_expr_may_raise(root, (const Node *) x->kexpr) || virtual_expr_may_raise(root, (const Node *) x->jexpr) ||
		virtual_expr_may_raise(root, (const Node *) x->resid) || (x->series.lo > 0 && x->series.step == 0))
		return false;
	for (int d = 0; d < x->ndims; d++)
		if (virtual_expr_may_raise(root, (const Node *) x->on[d]))
			return false;
	if (!x->unnest)
		return true;
	foreach_ptr(Node, q, x->elem_where)
		if (virtual_expr_may_raise(root, IsA(q, List) ? linitial((List *) q) : q))
			return false;
	return !virtual_expr_may_raise(root, (const Node *) x->where) &&
		!expr_may_raise(root, (const Node *) x->heap_where) &&
		!virtual_expr_may_raise(root, (const Node *) x->late_where) && !test_quals_may_raise(root, x->test_quals) &&
		!expr_may_raise(root, (const Node *) x->elem_array) && !expr_may_raise(root, (const Node *) x->stream_arrays);
}

bool
sift_agg_fuse_plan_ok(PlannerInfo *root, const SiftAggSpec *spec, bool *date_range_raises)
{
	return spec_exprs_ok(root, spec, date_range_raises);
}

static bool
col_cast_ok(const SiftAggCol *c, Bitmapset **f8_paths)
{
	if (c->jint)
		return false;
	if (c->jmember > 0)
	{
		if (c->typid == TEXTOID || c->typid == JSONBOID || c->jtype)
			return !c->jsonb_cast;
		if (c->typid != FLOAT8OID || c->jleaf <= 0)
			return false;
		*f8_paths = bms_add_member(*f8_paths, c->jleaf - 1);
		return true;
	}
	if (c->jleaf > 0 && !c->jtype && c->typid != TEXTOID && c->typid != JSONBOID)
	{
		if (c->typid != FLOAT8OID)
			return false;
		*f8_paths = bms_add_member(*f8_paths, c->jleaf - 1);
	}
	return true;
}

static bool
elem_cast_ok(const SiftAggXElem *el, Bitmapset **exact_paths, Bitmapset **f8_paths, bool *needs_uncond)
{
	const int	vleaf = el->fn == SAGG_E_EACH && el->ncols > 1 ? el->col_leaf[1] : el->group_leaf;

	if (el->fn == SAGG_E_UNNEST || el->fn == SAGG_E_PATH || el->fn == SAGG_E_ELEMS_INT)
		return true;
	if (el->group_leaf < 0)
		return false;
	if (el->vread >= SAGG_V_CAST && el->vread != SAGG_V_NUMBER)
	{
		if (el->vread == SAGG_V_CAST && vleaf >= 0)
			*f8_paths = bms_add_member(*f8_paths, vleaf);
		else
			*needs_uncond = true;
	}
	*exact_paths = bms_add_member(*exact_paths, el->group_leaf);
	if ((el->fn == SAGG_E_RECORDSET || el->fn == SAGG_E_MEMBERS || el->fn == SAGG_E_EACH))
		for (int c = 0; c < el->ncols; c++)
			if (!el->col_kind[c] && el->col_leaf[c] >= 0 && el->col_type[c] != TEXTOID && el->col_type[c] != JSONBOID)
			{
				*exact_paths = bms_add_member(*exact_paths, el->col_leaf[c]);
				if (el->fn == SAGG_E_RECORDSET && el->col_type[c] == FLOAT8OID)
					*f8_paths = bms_add_member(*f8_paths, el->col_leaf[c]);
			}
	return true;
}

static bool
agg_overflow_risk(const SiftAggCall *a)
{
	const SiftAggKind base = sift_agg_kind_base(a->kind);

	return sift_agg_folds_overflow(a) ||
		(a->arg.typid == NUMERICOID &&
		 (base == SAGG_SUM || base == SAGG_AVG || (a->kind >= SAGG_STDDEV_POP && a->kind <= SAGG_VAR_SAMP)));
}

static bool
agg_bounded_f8(const SiftAggSpec *spec, const SiftAggCall *a, const Bitmapset *f8_paths)
{
	if (a->arg.typid != FLOAT8OID || f8_paths == NULL || a->nxcols > 0 || a->arg2.typid != InvalidOid)
		return false;
	if (a->arg.jleaf > 0)
		return bms_is_member(a->arg.jleaf - 1, f8_paths);
	if (a->arg.src == SAGG_SRC_ELEM && spec->ext != NULL && spec->ext->unnest)
	{
		const SiftAggXElem *el = &spec->ext->elem;
		const int	vleaf = el->fn == SAGG_E_RECORDSET && a->arg.slot < el->ncols &&
			!el->col_kind[a->arg.slot] && el->col_type[a->arg.slot] == FLOAT8OID ? el->col_leaf[a->arg.slot] :
			el->fn == SAGG_E_EACH && el->ncols > 1 ? el->col_leaf[1] : el->group_leaf;

		return vleaf >= 0 && (el->fn == SAGG_E_RECORDSET || el->vread == SAGG_V_CAST) && bms_is_member(vleaf, f8_paths);
	}
	return false;
}

static bool
spec_has_agg_overflow(const SiftAggSpec *spec)
{
	for (int j = 0; j < spec->naggs; j++)
		if (agg_overflow_risk(&spec->agg[j]))
			return true;
	return false;
}

static const SiftAggFuseArm *
find_fuse_arm(EState *estate, const Plan *plan)
{
	if (estate == NULL || plan == NULL)
		return NULL;
	foreach_ptr(SiftAggFuseArm, arm, sift_agg_fuse_reg(estate)->arms)
		if (arm->owner != NULL && ((const PlanState *) arm->owner)->plan == plan)
			return arm;
	return NULL;
}

typedef struct PlanRaiseWalk
{
	EState	   *estate;
	const PlannedStmt *planned;
	uint8	   *sub_memo;		/* per subplan (2 bits per target_date_range_only): 0 unvisited, 1 visiting, 2 false, 3 true */
} PlanRaiseWalk;

static bool
plan_may_raise(PlanRaiseWalk *w, const Plan *plan, bool target_date_range_only)
{
	EState	   *estate = w->estate;
	const PlannedStmt *planned = w->planned;

	if (plan == NULL)
		return false;
	check_stack_depth();
	if (virtual_expr_may_raise(NULL, (const Node *) plan->targetlist) ||
		virtual_expr_may_raise(NULL, (const Node *) plan->qual) ||
		virtual_expr_may_raise(NULL, (const Node *) plan->initPlan))
		return true;
	switch (nodeTag(plan))
	{
		case T_Result:
			if (virtual_expr_may_raise(NULL, ((const Result *) plan)->resconstantqual))
				return true;
			break;
		case T_HashJoin:
			if (virtual_expr_may_raise(NULL, (const Node *) ((const HashJoin *) plan)->hashclauses) ||
				virtual_expr_may_raise(NULL, (const Node *) ((const HashJoin *) plan)->join.joinqual))
				return true;
			break;
		case T_MergeJoin:
			if (virtual_expr_may_raise(NULL, (const Node *) ((const MergeJoin *) plan)->mergeclauses) ||
				virtual_expr_may_raise(NULL, (const Node *) ((const MergeJoin *) plan)->join.joinqual))
				return true;
			break;
		case T_NestLoop:
			if (virtual_expr_may_raise(NULL, (const Node *) ((const NestLoop *) plan)->join.joinqual))
				return true;
			break;
		case T_IndexScan:
			if (virtual_expr_may_raise(NULL, (const Node *) ((const IndexScan *) plan)->indexqual) ||
				virtual_expr_may_raise(NULL, (const Node *) ((const IndexScan *) plan)->indexorderby))
				return true;
			break;
		case T_IndexOnlyScan:
			if (virtual_expr_may_raise(NULL, (const Node *) ((const IndexOnlyScan *) plan)->indexqual) ||
				virtual_expr_may_raise(NULL, (const Node *) ((const IndexOnlyScan *) plan)->indexorderby))
				return true;
			break;
		case T_BitmapIndexScan:
			if (virtual_expr_may_raise(NULL, (const Node *) ((const BitmapIndexScan *) plan)->indexqual))
				return true;
			break;
		case T_FunctionScan:
			if (virtual_expr_may_raise(NULL, (const Node *) ((const FunctionScan *) plan)->functions))
				return true;
			break;
		case T_ValuesScan:
			if (virtual_expr_may_raise(NULL, (const Node *) ((const ValuesScan *) plan)->values_lists))
				return true;
			break;
		case T_Limit:
			{
				const Limit *l = (const Limit *) plan;

				if (virtual_expr_may_raise(NULL, l->limitCount) || virtual_expr_may_raise(NULL, l->limitOffset))
					return true;
				break;
			}
		case T_SubqueryScan:
			if (plan_may_raise(w, ((const SubqueryScan *) plan)->subplan, target_date_range_only))
				return true;
			break;
		case T_CteScan:
			{
				const int	id = ((const CteScan *) plan)->ctePlanId;
				const int	shift = target_date_range_only ? 2 : 0;
				uint8		state;
				bool		raises;

				if (planned == NULL || w->sub_memo == NULL || id < 1 || id > list_length(planned->subplans))
					return true;
				state = (w->sub_memo[id - 1] >> shift) & 3;
				if (state != 0)
					return state != 2;
				w->sub_memo[id - 1] |= (uint8) (1 << shift);
				raises = plan_may_raise(w, (const Plan *) list_nth(planned->subplans, id - 1), target_date_range_only);
				w->sub_memo[id - 1] = (w->sub_memo[id - 1] & ~(3 << shift)) | (uint8) ((raises ? 3 : 2) << shift);
				return raises;
			}
		case T_Append:
			foreach_ptr(Plan, child, ((const Append *) plan)->appendplans)
				if (plan_may_raise(w, child, target_date_range_only))
					return true;
			break;
		case T_MergeAppend:
			foreach_ptr(Plan, child, ((const MergeAppend *) plan)->mergeplans)
				if (plan_may_raise(w, child, target_date_range_only))
					return true;
			break;
		case T_CustomScan:
			{
				const CustomScan *cs = (const CustomScan *) plan;
				const SiftAggFuseArm *arm = find_fuse_arm(estate, plan);

				if (arm != NULL)
					return arm->may_raise_exec && !(target_date_range_only && arm->date_range_only);
				if (virtual_expr_may_raise(NULL, (const Node *) cs->custom_scan_tlist))
					return true;
				if (sift_has_agg_spec(cs) && cs->custom_private != NIL)
				{
					const SiftAggSpec *spec = sift_agg_spec_unpack(cs->custom_private, NULL);
					bool		dr = false;

					if (spec->may_raise || !spec_exprs_ok(NULL, spec, &dr) || spec_has_agg_overflow(spec) ||
						((spec->date_range_raises || dr) && !target_date_range_only))
						return true;
				}
				foreach_ptr(Plan, child, cs->custom_plans)
					if (plan_may_raise(w, child, target_date_range_only))
						return true;
				break;
			}
		case T_ModifyTable:
		case T_LockRows:
		case T_ProjectSet:
		case T_TableFuncScan:
		case T_ForeignScan:
			return true;
		default:
			break;
	}
	return plan_may_raise(w, plan->lefttree, target_date_range_only) ||
		plan_may_raise(w, plan->righttree, target_date_range_only);
}

static bool
plan_exec_unconditional(PlanRaiseWalk *w, const Plan *plan, const Plan *target,
						bool target_date_range_only, bool check_siblings)
{
	if (plan == NULL)
		return false;
	if (plan == target)
		return true;
	switch (nodeTag(plan))
	{
		case T_Result:
			return ((const Result *) plan)->resconstantqual == NULL &&
				plan_exec_unconditional(w, plan->lefttree, target, target_date_range_only, check_siblings);
		case T_SubqueryScan:
			return plan_exec_unconditional(w, ((const SubqueryScan *) plan)->subplan, target,
										   target_date_range_only, check_siblings);
		case T_Agg:
		case T_WindowAgg:
		case T_Sort:
		case T_Unique:
		case T_Material:
		case T_Hash:
			return plan_exec_unconditional(w, plan->lefttree, target, target_date_range_only, check_siblings);
		case T_Append:
			foreach_ptr(Plan, child, ((const Append *) plan)->appendplans)
			{
				if (plan_exec_unconditional(w, child, target, target_date_range_only, check_siblings))
					return true;
				if (check_siblings && plan_may_raise(w, child, target_date_range_only))
					return false;
			}
			return false;
		case T_MergeAppend:
			foreach_ptr(Plan, child, ((const MergeAppend *) plan)->mergeplans)
			{
				if (plan_exec_unconditional(w, child, target, target_date_range_only, check_siblings))
					return true;
				if (check_siblings && plan_may_raise(w, child, target_date_range_only))
					return false;
			}
			return false;
		case T_MergeJoin:
		case T_HashJoin:
			return ((const Join *) plan)->jointype == JOIN_FULL &&
				(plan_exec_unconditional(w, plan->lefttree, target, target_date_range_only, check_siblings) ||
				 plan_exec_unconditional(w, plan->righttree, target, target_date_range_only, check_siblings));
		case T_CustomScan:
		{
			const CustomScan *cs = (const CustomScan *) plan;

			if (cs->methods != NULL && cs->methods->CustomName != NULL &&
				strcmp(cs->methods->CustomName, "Sift Two-Level Aggregate") == 0)
			{
				const List *dims_priv = list_length(cs->custom_private) >= 5 ? (const List *) list_nth(cs->custom_private, 4) : NIL;
				const List *dims = dims_priv != NIL ? (const List *) linitial(dims_priv) : NIL;
				const int	ndims = list_length(dims);
				const int	narms = list_length(cs->custom_plans) - ndims;

				if (narms < 0)
					return false;
				for (int d = 0; d < ndims; d++)
				{
					const Plan *dim = list_nth(cs->custom_plans, narms + d);
					const List *dm = list_nth_node(List, dims, d);

					if (plan_exec_unconditional(w, dim, target, target_date_range_only, check_siblings))
						return true;
					if (check_siblings &&
						(plan_may_raise(w, dim, target_date_range_only) ||
						 (list_length(dm) >= 2 && virtual_expr_may_raise(NULL, (const Node *) lsecond(dm)))))
						return false;
				}
				if (ndims > 0 || narms > 1)
					for (int i = 0; i < narms; i++)
					{
						const Plan *arm = list_nth(cs->custom_plans, i);

						if (plan_exec_unconditional(w, arm, target, target_date_range_only, check_siblings))
							return true;
						if (check_siblings && plan_may_raise(w, arm, target_date_range_only))
							return false;
					}
			}
			return false;
		}
		default:
			return false;
	}
}

static void
collect_init_plans(const Plan *p, List **inits)
{
	if (p == NULL)
		return;
	foreach_ptr(SubPlan, sp, p->initPlan)
		if (sp->parParam == NIL && sp->args == NIL)
			*inits = lappend(*inits, sp);
	collect_init_plans(p->lefttree, inits);
	if (!IsA(p, NestLoop))
		collect_init_plans(p->righttree, inits);
	if (IsA(p, SubqueryScan))
		collect_init_plans(((const SubqueryScan *) p)->subplan, inits);
	else if (IsA(p, Append))
		foreach_ptr(Plan, c, ((const Append *) p)->appendplans)
			collect_init_plans(c, inits);
	else if (IsA(p, MergeAppend))
		foreach_ptr(Plan, c, ((const MergeAppend *) p)->mergeplans)
			collect_init_plans(c, inits);
	else if (IsA(p, CustomScan))
		foreach_ptr(Plan, c, ((const CustomScan *) p)->custom_plans)
			collect_init_plans(c, inits);
}

bool
sift_agg_fuse_const_params(EState *estate, const Plan *arm_plan)
{
	const PlannedStmt *planned = estate != NULL ? estate->es_plannedstmt : NULL;
	PlanRaiseWalk w = {.estate = estate,.planned = planned};
	List	   *inits = NIL;
	Bitmapset  *const_params = NULL;
	bool		changed = true;
	bool		ok;

	if (arm_plan == NULL || arm_plan->extParam == NULL)
		return true;
	if (planned == NULL || !plan_exec_unconditional(&w, planned->planTree, arm_plan, false, false))
		return false;
	collect_init_plans(planned->planTree, &inits);
	while (changed)
	{
		changed = false;
		foreach_ptr(SubPlan, sp, inits)
		{
			const Plan *sub = sp->plan_id >= 1 && sp->plan_id <= list_length(planned->subplans) ?
				list_nth(planned->subplans, sp->plan_id - 1) : NULL;

			if (sub == NULL || (sub->extParam != NULL && !bms_is_subset(sub->extParam, const_params)))
				continue;
			foreach_int(pid, sp->setParam)
				if (!bms_is_member(pid, const_params))
				{
					const_params = bms_add_member(const_params, pid);
					changed = true;
				}
		}
	}
	ok = bms_is_subset(arm_plan->extParam, const_params);
	bms_free(const_params);
	list_free(inits);
	return ok;
}

bool
sift_agg_fuse_arm_ok(const SiftAggSpec *spec, const SiftAggScanSrc *sources, int nsources,
					 EState *estate, const Plan *arm_plan,
					 bool *may_raise_exec_out, bool *date_range_only_out)
{
	const PlannedStmt *planned = estate != NULL ? estate->es_plannedstmt : NULL;
	PlanRaiseWalk w = {.estate = estate, .planned = planned,
		.sub_memo = planned != NULL && planned->subplans != NIL ? palloc0(list_length(planned->subplans)) : NULL};
	Bitmapset  *f8_paths = NULL;
	Bitmapset  *exact_paths = NULL;
	bool		ok = true;
	bool		needs_uncond = spec->date_range_raises;
	bool		other_raise = false;
	bool		f8_bounded = true;
	bool		exact_ok = true;

	if (spec->may_raise || expr_may_raise(NULL, (const Node *) spec->vqual) ||
		expr_may_raise(NULL, (const Node *) spec->filter) || expr_may_raise(NULL, (const Node *) spec->indexqual))
	{
		if (w.sub_memo != NULL)
			pfree(w.sub_memo);
		return false;
	}
	if (arm_plan != NULL && IsA(arm_plan, CustomScan))
		foreach_ptr(Plan, cp, ((const CustomScan *) arm_plan)->custom_plans)
			if (plan_may_raise(&w, cp, false))
				other_raise = true;
	for (int i = 0; i < spec->nkeys && ok; i++)
		ok = col_cast_ok(&spec->key[i], &f8_paths);
	for (int j = 0; j < spec->naggs && ok; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		ok = col_cast_ok(&a->arg, &f8_paths) && col_cast_ok(&a->arg2, &f8_paths);
		for (int c = 0; c < a->nxcols && ok; c++)
			ok = col_cast_ok(&a->xcol[c], &f8_paths);
		needs_uncond |= agg_overflow_risk(a);
	}
	for (int i = 0; i < spec->nfcols && ok; i++)
		ok = col_cast_ok(&spec->fcol[i], &f8_paths);
	for (int k = 0; k < spec->nderive && ok; k++)
	{
		const SiftAggDerive *d = &spec->derive[k];

		if (d->kind == SVD_PG_EXPR)
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(spec, d, &it);
			for (int c = 0; c < it.nin && ok; c++)
				if (it.col[c].src == SAGG_SRC_ATTR && sift_agg_vatt_is_json(it.col[c].attno))
				{
					const SiftAggCol vc = sift_agg_spec_vatt_col(spec, it.col[c].attno, it.col[c].typid, it.col[c].scale);

					ok = col_cast_ok(&vc, &f8_paths);
				}
		}
		else
		{
			ok = col_cast_ok(&d->src, &f8_paths);
			for (int c = 0; c < d->ncond && ok; c++)
				ok = col_cast_ok(&d->cond[c], &f8_paths);
		}
	}
	if (ok && spec->ext != NULL && spec->ext->unnest)
	{
		ok = elem_cast_ok(&spec->ext->elem, &exact_paths, &f8_paths, &other_raise);
		for (int s = 0; s < spec->ext->nstreams && ok; s++)
			ok = elem_cast_ok(&spec->ext->streams[s], &exact_paths, &f8_paths, &other_raise);
	}
	for (int k = 0; k < nsources && ok; k++)
	{
		const SiftAggScanSrc *s = &sources[k];
		Relation	host = s->index != NULL ? s->index : s->heap;
		const bool	is_table = s->index == NULL;

		if (f8_paths != NULL)
		{
			if (s->ops->jsonb != NULL && s->ops->jsonb->float8_paths_bounded != NULL)
			{
				if (!s->ops->jsonb->float8_paths_bounded(host, is_table, f8_paths, 0x1p400))
				{
					f8_bounded = false;
					if (spec->ext == NULL || !spec->ext->unnest)
						ok = false;
					else
						other_raise = true;
				}
			}
			else
			{
				f8_bounded = false;
				other_raise = true;
			}
		}
		if (ok && exact_paths != NULL &&
			(s->ops->jsonb == NULL || s->ops->jsonb->paths_exact == NULL || !s->ops->jsonb->paths_exact(host, is_table, exact_paths)))
		{
			exact_ok = false;
			other_raise = true;
		}
	}
	for (int j = 0; j < spec->naggs && ok && !other_raise; j++)
		if (agg_overflow_risk(&spec->agg[j]) && !(f8_bounded && exact_ok && agg_bounded_f8(spec, &spec->agg[j], f8_paths)))
			other_raise = true;
	if (spec->ext != NULL && spec->ext->unnest &&
		virtual_expr_may_raise(NULL, (const Node *) spec->ext->late_probe) &&
		(!exact_ok || !f8_bounded || other_raise))
		other_raise = true;
	needs_uncond |= other_raise;
	if (ok && needs_uncond)
		ok = planned != NULL && arm_plan != NULL &&
			plan_exec_unconditional(&w, planned->planTree, arm_plan, spec->date_range_raises && !other_raise, true);
	if (may_raise_exec_out != NULL)
		*may_raise_exec_out = spec->date_range_raises || other_raise;
	if (date_range_only_out != NULL)
		*date_range_only_out = spec->date_range_raises && !other_raise;
	if (w.sub_memo != NULL)
		pfree(w.sub_memo);
	bms_free(f8_paths);
	bms_free(exact_paths);
	return ok;
}
