/*
 * agg/join/common.c - shared join and star planning helpers (agg/plan/int.h):
 * key-type compatibility, equivalence-class checks, dimension readability and budget checks,
 * join-clause iteration, key-share pruning, probe charging, and path submission.
 */
#include "postgres.h"

#include "access/nbtree.h"
#include "access/transam.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"

#include "agg/cost/card.h"
#include "agg/datum.h"
#include "agg/ext.h"
#include "agg/ht/ht.h"
#include "agg/join/push.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/part.h"
#include "agg/plan/rows.h"
#include "agg/star/run.h"
#include "core/int_key.h"

static bool
text_type(Oid t)
{
	return t == TEXTOID || t == VARCHAROID;
}

static bool
float_type(Oid t)
{
	return t == FLOAT4OID || t == FLOAT8OID;
}

bool
sift_agg_date_ts_pair(Oid a, Oid b)
{
	return (a == DATEOID && b == TIMESTAMPOID) || (a == TIMESTAMPOID && b == DATEOID);
}

/* A fixed-length, noncollatable type like uuid whose btree equality is the equality of its bytes. */
static bool
image_key_type(Oid t)
{
	Oid			opc,
				proc;
	int16		len;
	bool		byval;

	get_typlenbyval(t, &len, &byval);
	if (len <= 0 || byval || OidIsValid(get_typcollation(t)))
		return false;
	opc = GetDefaultOpClass(t, BTREE_AM_OID);
	if (!OidIsValid(opc))
		return false;
	proc = get_opfamily_proc(get_opclass_family(opc), t, t, BTEQUALIMAGE_PROC);
	return OidIsValid(proc) && DatumGetBool(OidFunctionCall1(proc, ObjectIdGetDatum(get_opclass_input_type(opc))));
}

/* the join of the keys is one of the bytes' equality of one class: the same type, two integer or float types, date = timestamp, or two texts compared by a byte-equal collation */
bool
sift_agg_key_types_agree(Oid ftype, Oid dtype, Oid inputcollid)
{
	if (text_type(ftype) && text_type(dtype))
		return sift_text_bytes_equal(inputcollid);
	if (sift_oid_is_int(ftype))
		return sift_oid_is_int(dtype);
	if (float_type(ftype))
		return float_type(dtype);
	if (sift_agg_date_ts_pair(ftype, dtype))
		return true;
	return ftype == dtype &&
		(ftype == DATEOID || ftype == TIMESTAMPOID || ftype == TIMESTAMPTZOID || ftype == BOOLOID || ftype == NUMERICOID || image_key_type(ftype));
}

/* a key the tables hold: an integer, float, numeric, date/timestamp, bool, text, or the bytes of an image_key_type */
bool
sift_agg_key_type_ok(Oid typid)
{
	const SiftAggClass cls = sift_agg_class(typid);

	return cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_F64 || cls == SAGG_C_BOOL || cls == SAGG_C_TEXT || image_key_type(typid);
}

/* the class equates expressions of the query: a sort key (GROUP BY, ORDER BY) is a class of its one expression, which joins nothing */
bool
sift_agg_ec_equates(const EquivalenceClass *ec)
{
	int			n = 0;

	foreach_node(EquivalenceMember, em, ec->ec_members)
		n += !em->em_is_child;
	return n > 1;
}

/* the class uses a builtin btree opfamily and its sources name no user-defined equality operator */
bool
sift_agg_std_ec_ops(const EquivalenceClass *ec)
{
	bool		has_std = false;

	foreach_oid(opf, ec->ec_opfamilies)
		has_std |= opf < FirstNormalObjectId;
	if (!has_std)
		return false;
	foreach_node(RestrictInfo, ri, ec->ec_sources)
		if (!IsA(ri->clause, OpExpr) || ((const OpExpr *) ri->clause)->opno >= FirstNormalObjectId)
			return false;
	return true;
}

#define SEEN_STACK	64

/* adds the clause to the open-addressed set of cap slots (a power of 2, more than the clauses added); false when it was in */
static bool
seen_add(const RestrictInfo **tab, uint32 cap, const RestrictInfo *ri)
{
	uint32		at = (uint32) murmurhash64((uint64) (uintptr_t) ri) & (cap - 1);

	for (; tab[at] != NULL; at = (at + 1) & (cap - 1))
		if (tab[at] == ri)
			return false;
	tab[at] = ri;
	return true;
}

bool
sift_agg_join_for_clauses(PlannerInfo *root, Relids base, bool (*fn) (RestrictInfo *ri, void *arg), void *arg)
{
	const RestrictInfo *stack[SEEN_STACK] = {0};
	const RestrictInfo **seen = stack;
	uint32		cap = SEEN_STACK;
	int			total = 0,
				r = -1;
	bool		ok = true;

	while ((r = bms_next_member(base, r)) >= 0)
		if (root->simple_rel_array[r] != NULL)
			total += list_length(root->simple_rel_array[r]->joininfo);
	if (total * 2 > SEEN_STACK)
	{
		cap = pg_nextpower2_32(total * 2);
		seen = palloc0(cap * sizeof(*seen));
	}
	for (r = -1; ok && (r = bms_next_member(base, r)) >= 0;)
	{
		const RelOptInfo *rel = root->simple_rel_array[r];

		if (rel == NULL)
			continue;
		foreach_node(RestrictInfo, ri, rel->joininfo)
			if (seen_add(seen, cap, ri) && !fn(ri, arg))
			{
				ok = false;
				break;
			}
	}
	if (seen != stack)
		pfree(seen);
	return ok;
}

static bool
key_op_joinable(const OpExpr *op)
{
	Oid			lt,
				rt;

	if (list_length(op->args) != 2 || op->opno >= FirstNormalObjectId)
		return false;
	lt = exprType(linitial(op->args));
	rt = exprType(lsecond(op->args));
	return op_hashjoinable(op->opno, lt) || (sift_agg_date_ts_pair(lt, rt) && op_mergejoinable(op->opno, lt));
}

const OpExpr *
sift_agg_join_key_op(const RestrictInfo *ri, bool *null_safe)
{
	const bool	ns = null_safe != NULL && is_notclause(ri->clause) && IsA(get_notclausearg(ri->clause), DistinctExpr);
	const OpExpr *op = ns ? (const OpExpr *) get_notclausearg(ri->clause) : (const OpExpr *) ri->clause;

	if (null_safe != NULL)
		*null_safe = ns;
	return (IsA(ri->clause, OpExpr) || ns) && key_op_joinable(op) ? op : NULL;
}

/*
 * the rows of the base relation b change from one read to the next (a volatile function), or may (a sub-select that keeps some of its rows with LIMIT or OFFSET: *limited); a sub-select is the query
 * its subroot planned (none: it was proven empty)
 */
static bool
reads_volatile(PlannerInfo *root, const RelOptInfo *b, bool *limited)
{
	const Query *q;

	if (contain_volatile_functions((Node *) b->baserestrictinfo) || contain_volatile_functions((Node *) b->reltarget->exprs))
		return true;
	switch (b->rtekind)
	{
		case RTE_FUNCTION:
			return contain_volatile_functions((Node *) planner_rt_fetch(b->relid, root)->functions);
		case RTE_VALUES:
			return contain_volatile_functions((Node *) planner_rt_fetch(b->relid, root)->values_lists);
		case RTE_SUBQUERY:
			if (b->subroot == NULL)
				return false;
			q = b->subroot->parse;
			*limited |= q->limitCount != NULL || q->limitOffset != NULL;
			return contain_volatile_functions((Node *) q);
		default:
			return false;
	}
}

/*
 * a relation whose plan (any plan of it that takes no parameter) the node reads whole: a table, a VALUES list, a CTE, a sub-select or a function, or the result of a join of such relations (a join
 * tree under a semi or anti join). The node reads it again for each part of its keys when it does not fit the budget, so its rows must be the same at every read: nothing of it is volatile, and
 * a sub-select with LIMIT or OFFSET fits twice over, so that it is read once
 */
static bool
base_rel_readable(PlannerInfo *root, RelOptInfo *rel, bool *limited)
{
	return (rel->rtekind == RTE_RELATION || rel->rtekind == RTE_VALUES || rel->rtekind == RTE_CTE || rel->rtekind == RTE_SUBQUERY || rel->rtekind == RTE_FUNCTION) &&
		!reads_volatile(root, rel, limited);
}

bool
sift_agg_dim_rel_readable_lim(PlannerInfo *root, RelOptInfo *rel, bool *limited)
{
	int			r = -1;

	if (rel->lateral_relids != NULL || rel->cheapest_total_path == NULL || rel->cheapest_total_path->param_info != NULL)
		return false;
	if (rel->reloptkind == RELOPT_BASEREL)
		return base_rel_readable(root, rel, limited);
	if (rel->reloptkind != RELOPT_JOINREL)
		return false;
	while ((r = bms_next_member(rel->relids, r)) >= 0)
		if (root->simple_rel_array[r] != NULL && !base_rel_readable(root, root->simple_rel_array[r], limited))
			return false;
	return true;
}

/* the bytes the hash form of the table of the relation takes */
double
sift_agg_dim_hash_bytes(const RelOptInfo *rel)
{
	return rel->rows * (rel->reltarget->width + 48.0);
}

/* Trace a single integer key Var through non-setop CTEs/subqueries to an underlying base relation Var. */
static bool
resolve_dim_key_span(PlannerInfo *root, const Var *dvar, int64 *lo, int64 *hi, bool *direct_rel)
{
	PlannerInfo *cur = root;
	const Var  *v = dvar;

	for (int depth = 0; depth < 8 && cur != NULL && v != NULL; depth++)
	{
		RangeTblEntry *rte;
		PlannerInfo *sub;
		const TargetEntry *te;
		const Var  *next;

		if (v->varattno <= 0 || v->varno == 0 || v->varno >= (Index) cur->simple_rel_array_size)
			return false;
		rte = cur->simple_rte_array[v->varno];
		if (rte == NULL)
			return false;
		if (rte->rtekind == RTE_RELATION)
		{
			*direct_rel = (depth == 0);
			return sift_agg_stat_int_span(cur, v, true, lo, hi, NULL, NULL);
		}
		if (rte->rtekind == RTE_CTE && !rte->self_reference)
			sub = sift_agg_cte_root(cur, rte);
		else if (rte->rtekind == RTE_SUBQUERY && cur->simple_rel_array[v->varno] != NULL)
			sub = cur->simple_rel_array[v->varno]->subroot;
		else
			return false;
		if (sub == NULL || sub->parse == NULL || sub->parse->setOperations != NULL)
			return false;
		te = get_tle_by_resno(sub->parse->targetList, v->varattno);
		next = te != NULL && !te->resjunk ? sift_agg_plain_var((const Node *) te->expr) : NULL;
		if (next == NULL || next->vartype != v->vartype)
			return false;
		cur = sub;
		v = next;
	}
	return false;
}

double
sift_agg_dim_dense_bytes(PlannerInfo *root, const RelOptInfo *rel, SiftAggJoinMode mode,
						 int nkeys, const Var *dvar, Oid ftype, uint64 budget,
						 double *span_out, bool *sparse_out)
{
	const double hash_bytes = sift_agg_dim_hash_bytes(rel);
	double		span = 0;
	bool		sparse = false;
	bool		direct_rel = false;
	double		bytes = hash_bytes;

	if (nkeys == 1 && !sift_star_period(mode) && !sift_star_preserves_dim(mode) &&
		(rel->reloptkind == RELOPT_BASEREL || rel->reloptkind == RELOPT_JOINREL) &&
		dvar != NULL && IsA(dvar, Var) && dvar->varattno > 0 &&
		ftype == dvar->vartype &&
		(dvar->vartype == INT2OID || dvar->vartype == INT4OID || dvar->vartype == INT8OID || dvar->vartype == DATEOID))
	{
		int64		lo,
					hi;

		if (resolve_dim_key_span(root, dvar, &lo, &hi, &direct_rel))
			span = Max((double) hi - (double) lo + 1, rel->rows);
	}
	if (span > 0)
	{
		Oid			ptypes[SIFT_STAR_MAX_PAY];
		int			npay = 0;
		double		dense;

		foreach_ptr(Node, n, rel->reltarget->exprs)
			if (npay < SIFT_STAR_MAX_PAY && !(IsA(n, Var) && ((const Var *) n)->varno == dvar->varno && ((const Var *) n)->varattno == dvar->varattno))
				ptypes[npay++] = exprType(n);
		dense = sift_agg_star_dim_bytes(mode, dvar->vartype, ptypes, npay, rel->rows, rel->reltarget->width, span, budget);
		sparse = dense < 0 || dense > hash_bytes * 2;
		if (!sparse)
		{
			/* Only undercut hash_bytes for direct base relations; CTE/subquery spans guard against sparse growth. */
			if (direct_rel)
				bytes = Min(hash_bytes, dense);
		}
		else
			span = 0;
	}
	if (span_out != NULL)
		*span_out = span;
	if (sparse_out != NULL)
		*sparse_out = sparse;
	return bytes;
}

bool
sift_agg_dim_rel_readable(PlannerInfo *root, RelOptInfo *rel)
{
	bool		limited = false;

	return sift_agg_dim_rel_readable_lim(root, rel, &limited);
}

bool
sift_agg_dim_rel_ok(PlannerInfo *root, RelOptInfo *rel, int ndims)
{
	const uint64 budget = sift_agg_star_budget(ndims);
	bool		limited = false;

	return sift_agg_dim_rel_readable_lim(root, rel, &limited) && sift_agg_dim_hash_bytes(rel) * (limited ? 2 : 1) <= (double) budget;
}

bool
sift_agg_dim_rel_passes(PlannerInfo *root, RelOptInfo *rel, int ndims, SiftAggJoinMode mode, bool on_pairs)
{
	bool		limited = false;

	return sift_agg_dim_rel_ok(root, rel, ndims) || (sift_agg_dim_rel_readable_lim(root, rel, &limited) && !limited && sift_star_chunks(mode, on_pairs));
}

bool
sift_agg_in_target(const RelOptInfo *rel, const Var *v)
{
	foreach_ptr(Node, n, rel->reltarget->exprs)
	{
		const Var  *t = sift_agg_plain_var(n);

		if (t != NULL && t->varattno == v->varattno && t->varno == v->varno)
			return true;
	}
	return false;
}

void
sift_agg_join_key_prune_one(AggPlan *p, const Var *fvar, RelOptInfo *dim_rel, const Var *dvar)
{
	double		keys = 0;
	const AttrNumber lead = sift_agg_base_lead_att(p->relid, p->is_table, p->index);
	const double share = sift_agg_join_key_share(p->root, p->rel, lead, fvar, dim_rel, dvar, &keys);

	if (share < p->spec.key_share)
	{
		p->spec.key_share = share;
		p->spec.key_runs = keys;
	}
}

double
sift_agg_join_charge_and_lift(const RelOptInfo *fact, RelOptInfo *output_rel, double guess, double skew, double input_rows, double *charge)
{
	if (charge != NULL)
		sift_agg_charge_probes(fact, Max(guess, skew), &charge[fact->relid], output_rel);
	return guess > 1.0 ? input_rows * guess : 0;
}

void
sift_agg_join_add_result(AggPlan *p, uint32 topk, GroupPathExtraData *extra, List *group_exprs, List *children, Cost startup, Cost total, double input_rows)
{
	if (topk > 0)
		sift_agg_rows_add(p, topk, input_rows, input_rows, sift_agg_plan_rows_scan_price(p, input_rows), children, startup, total);
	else
		sift_agg_add_join_path(p, group_exprs, sift_agg_having(extra), children, startup, total, input_rows);
}
