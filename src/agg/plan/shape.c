/*
 * agg/plan/shape.c - the questions the planner asks before it offers the path of an operator of this directory (agg/plan/shape.h).
 */
#include "postgres.h"

#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"

#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/qual.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "agg/source_rel.h"
#include "agg/plan/shape.h"
#include "core/limits.h"

/* ---- FILTER ---- */

struct SiftFilterReg
{
	MemoryContext cx;
	int			n;
	uint8	   *bytes[SIFT_PIVOT_MAX_FILTERS];
	uint32		len[SIFT_PIVOT_MAX_FILTERS];
};

SiftFilterReg *
sift_freg_create(MemoryContext cx)
{
	SiftFilterReg *r = MemoryContextAllocZero(cx, sizeof(SiftFilterReg));

	r->cx = cx;
	return r;
}

int
sift_freg_add(SiftFilterReg *r, const void *canon, uint32 len)
{
	for (int i = 0; i < r->n; i++)
		if (r->len[i] == len && (len == 0 || memcmp(r->bytes[i], canon, len) == 0))
			return i;
	if (r->n >= sift_limit(pivot_filters, SIFT_PIVOT_MAX_FILTERS))
		return -1;
	r->bytes[r->n] = MemoryContextAlloc(r->cx, Max(len, 1));
	if (len > 0)
		memcpy(r->bytes[r->n], canon, len);
	r->len[r->n] = len;
	return r->n++;
}

int
sift_freg_count(const SiftFilterReg *r)
{
	return r != NULL ? r->n : 0;
}

void
sift_freg_truncate(SiftFilterReg *r, int n)
{
	if (r != NULL && n >= 0 && n < r->n)
		r->n = n;
}

/* ---- Grace join ---- */

/* an entry of the hash table (a hash, a pointer, a length) and the header of the stored tuple, on top of its width */
#define SHAPE_BUILD_ROW_OVERHEAD	40.0

uint64
sift_shape_build_bytes(double rows, double width)
{
	const double bytes = rows * (width + SHAPE_BUILD_ROW_OVERHEAD);

	return bytes >= 9.0e18 ? UINT64_MAX / 2 : (uint64) bytes;
}

SiftShapeVerdict
sift_shape_join(const SiftJoinShape *s, SiftJoinType *type)
{
	switch (s->type)
	{
		case SSJ_INNER:
			*type = SGJ_INNER;
			break;
		case SSJ_LEFT:
			*type = SGJ_LEFT;
			break;
		case SSJ_RIGHT:
			*type = SGJ_RIGHT;
			break;
		case SSJ_FULL:
			*type = SGJ_FULL;
			break;
		case SSJ_SEMI:
			*type = SGJ_SEMI;
			break;
		case SSJ_ANTI:
			*type = SGJ_ANTI;
			break;
		default:
			return SSV_JOIN_TYPE;
	}
	if (s->nequi == 0)
		return SSV_JOIN_NO_EQUI;
	if (s->nunhashable > 0)
		return SSV_JOIN_UNHASHABLE;
	return SSV_OK;
}

/* ---- ASOF ---- */

SiftShapeVerdict
sift_shape_asof(const SiftAsofShape *s, SiftAsofSpec *spec)
{
	const bool	backward = s->ts_cmp == SAC_LE || s->ts_cmp == SAC_LT;

	if (s->type != SSJ_LEFT && s->type != SSJ_INNER)
		return SSV_ASOF_JOIN_TYPE;
	if (!s->on_true)
		return SSV_ASOF_ON;
	if (!s->single_table)
		return SSV_ASOF_SUBQUERY;
	if (!s->limit_one)
		return SSV_ASOF_LIMIT;
	if (s->has_offset)
		return SSV_ASOF_OFFSET;
	if (s->nsort != 1 || !s->sort_on_ts)
		return SSV_ASOF_ORDER;
	if (s->nkey_eq == 0)
		return SSV_ASOF_NO_KEY;
	if (s->nkey_eq > 1)
		return SSV_ASOF_KEYS;
	if (s->nts_cmp != 1)
		return SSV_ASOF_TS_QUAL;
	if (s->nother > 0)
		return SSV_ASOF_OTHER_QUAL;
	if (!s->types_ok)
		return SSV_ASOF_TYPE;
	if (backward != s->sort_desc)
		return SSV_ASOF_ORDER;
	*spec = (SiftAsofSpec) {.dir = backward ? SIFT_ASOF_BACKWARD : SIFT_ASOF_FORWARD,.strict = s->ts_cmp == SAC_LT || s->ts_cmp == SAC_GT};
	return SSV_OK;
}

/* ---- date_bin ---- */

SiftShapeVerdict
sift_shape_datebin(const SiftDateBinShape *s, SiftDateBin *out)
{
	if (!s->stride_const || !s->origin_const || s->stride_null || s->origin_null)
		return SSV_DATEBIN_ARGS;
	if (!s->source_ok)
		return SSV_DATEBIN_TYPE;
	sift_datebin_init(out, &s->stride, s->origin);
	switch (out->stride_status)
	{
		case SDB_OK:
			return SSV_OK;
		case SDB_ORIGIN_RANGE:
			return SSV_DATEBIN_ORIGIN;
		case SDB_STRIDE_MONTHS:
			return SSV_DATEBIN_MONTHS;
		default:
			return SSV_DATEBIN_STRIDE;
	}
}

/* ---- windows ---- */

static bool
winx_arg_type(SiftVecType t)
{
	return t == SVEC_I32 || t == SVEC_I64 || t == SVEC_F64 || t == SVEC_NUM64 || t == SVEC_NUM128;
}

SiftShapeVerdict
sift_shape_winx(const SiftWinShape *s)
{
	bool		needed = false;

	if (!s->window_mode || s->topk || !s->frame_from_start)
		return SSV_WIN_FRAME;
	for (int i = 0; i < s->nfuncs; i++)
	{
		const SiftWinShapeFunc *f = &s->func[i];
		const bool	takes_arg = f->kind >= SWX_COUNT;

		if (!f->known)
			return SSV_WIN_FUNC;
		if (takes_arg && !winx_arg_type(f->arg_type))
			return SSV_WIN_TYPE;
		needed |= f->has_filter || sift_winx_is_var(f->kind) || (takes_arg && (f->arg_type == SVEC_NUM64 || f->arg_type == SVEC_NUM128));
	}
	return needed ? SSV_OK : SSV_WIN_NO_NEED;
}

bool
sift_agg_plan_query_ok(PlannerInfo *root, RelOptInfo *output_rel)
{
	const Query *parse = root->parse;

	return sift_enable_agg && !parse->hasDistinctOn && !parse->hasTargetSRFs &&
		(parse->hasAggs || parse->groupClause != NIL || parse->distinctClause != NIL) && output_rel->reltarget != NULL &&
		!sift_agg_nulled_placeholder((Node *) list_make3(parse->targetList, parse->havingQual, parse->jointree), root);
}

bool
sift_agg_plan_fact_ok(PlannerInfo *root, RelOptInfo *rel)
{
	const RangeTblEntry *rte;

	if (rel->reloptkind != RELOPT_BASEREL || rel->lateral_relids != NULL || agg_query_has_rls(root) || !agg_rel_security_ok(root, rel) ||
		sift_agg_reads_other_score(root, rel->relid))
		return false;
	rte = planner_rt_fetch(rel->relid, root);
	return sift_agg_rte_stored(rte) && !rte->inh && rte->tablesample == NULL && sift_agg_rel_has_source(root, rel);
}

Relids
sift_agg_plan_base_relids(PlannerInfo *root, RelOptInfo *rel)
{
	Relids		base = NULL;
	int			r = -1;

	while ((r = bms_next_member(rel->relids, r)) >= 0)
		if (r < root->simple_rel_array_size && root->simple_rel_array[r] != NULL && root->simple_rel_array[r]->reloptkind == RELOPT_BASEREL)
			base = bms_add_member(base, r);
	return base;
}

bool
sift_agg_plan_shape(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel)
{
	RangeTblEntry *rte;

	if (!sift_agg_plan_query_ok(root, output_rel) ||
		(input_rel->reloptkind != RELOPT_BASEREL && input_rel->reloptkind != RELOPT_OTHER_MEMBER_REL))
		return false;
	rte = planner_rt_fetch(input_rel->relid, root);
	return rte->rtekind == RTE_RELATION && rte->tablesample == NULL && input_rel->lateral_relids == NULL && output_rel->reltarget != NULL && agg_rel_security_ok(root, input_rel) &&
		((sift_agg_rte_stored(rte) && !rte->inh) ||
		 (rte->relkind == RELKIND_PARTITIONED_TABLE && rte->inh && input_rel->reloptkind == RELOPT_BASEREL && input_rel->part_scheme != NULL));
}

typedef struct DependentCols
{
	List	   *keys;
	List	   *grouped;
} DependentCols;

/* a column the output reads that is no key and no argument of an aggregate: PostgreSQL allows it only when the keys decide it (a primary key), so it is one more key that splits no group.
 * So is a key of the statement PostgreSQL dropped (a constant of its equivalence class) that reads a column: it is the key, not the columns it reads, which may split its groups */
static bool
dependent_cols(Node *n, DependentCols *c)
{
	if (n == NULL || list_member(c->keys, n) || IsA(n, Aggref) || IsA(n, GroupingFunc) || IsA(n, WindowFunc))
		return false;
	if ((IsA(n, Var) && ((Var *) n)->varlevelsup == 0) || (list_member(c->grouped, n) && contain_var_clause(n)))
	{
		c->keys = lappend(c->keys, n);
		return false;
	}
	return expression_tree_walker(n, dependent_cols, c);
}

List *
sift_agg_group_exprs_of(PlannerInfo *root)
{
	const PathTarget *target = root->upper_targets[UPPERREL_GROUP_AGG];
	DependentCols c = {NIL, get_sortgrouplist_exprs(root->parse->groupClause, root->parse->targetList)};

	foreach_node(SortGroupClause, sgc, root->processed_groupClause)
		c.keys = lappend(c.keys, get_sortgroupclause_expr(sgc, root->parse->targetList));
	if (target != NULL && root->parse->groupingSets == NIL)
		dependent_cols((Node *) target->exprs, &c);
	return c.keys;
}
