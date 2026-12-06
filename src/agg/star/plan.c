/*
 * agg/star/plan.c - the join of a fact table to up to SIFT_STAR_MAX_DIMS small relations as part of the aggregate scan of Sift Aggregate. The join is the one the query makes of the relations of
 * the group's input: each relation but the fact table is a dimension, an inner or left join of the fact on equalities of its columns (those the planner knows as equivalences of the query and the ON
 * clauses of the left joins), whose plan (any plan of the relation that takes no parameter) the node reads whole into a hash table before it scans the fact table. A join that is anything else
 * (an inequality, a condition on two dimensions, a full, right, semi or anti join, a lateral relation) is not the node's, and the query keeps the plan of PostgreSQL.
 *
 * The keys and aggregates of the statement may name the fact table's columns and the columns of the dimensions (their rows are looked up in the batch), nothing else: any other qual of the join
 * or the output has no place in the node.
 */
#include "postgres.h"

#include "access/nbtree.h"
#include "access/transam.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator.h"
#include "catalog/pg_statistic.h"
#include "commands/defrem.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"

#include "agg/ht/ht.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/part.h"
#include "agg/plan/qual.h"
#include "agg/plan/rows.h"
#include "agg/refuse.h"
#include "agg/unnest/exists.h"
#include "agg/cost/card.h"
#include "agg/cost/model.h"
#include "agg/datum.h"
#include "agg/dim_keys.h"
#include "agg/ext.h"
#include "agg/expr/pg.h"
#include "agg/ht/generic.h"
#include "agg/join/found.h"
#include "agg/join/pairs.h"
#include "agg/join/push.h"
#include "agg/join/series_plan.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/settings.h"
#include "agg/source_rel.h"
#include "agg/star/run.h"

typedef struct StarDim
{
	RelOptInfo *rel;
	Path	   *path;			/* the plan the node reads it with */
	bool		left;			/* the right side of a left join of the query */
	bool		limited;		/* a sub-select with LIMIT or OFFSET: it must fit twice over (dim_rel_readable) */
	double		span;			/* SiftAggXDim.span */
	bool		sparse;			/* SiftAggXDim.sparse */
	int			nkeys;
	const Var  *fvar[SIFT_STAR_MAX_KEYS];
	const Var  *dvar[SIFT_STAR_MAX_KEYS];
} StarDim;

static bool
int_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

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

static bool
date_ts_pair(Oid a, Oid b)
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
	if (int_type(ftype))
		return int_type(dtype);
	if (float_type(ftype))
		return float_type(dtype);
	if (date_ts_pair(ftype, dtype))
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

static int
dim_of(const StarDim *dims, int nd, Index rti)
{
	for (int i = 0; i < nd; i++)
		if (dims[i].rel->relid == rti)
			return i;
	return -1;
}

static bool
add_key(StarDim *d, const Var *f, const Var *v, Oid inputcollid)
{
	for (int k = 0; k < d->nkeys; k++)
		if (d->fvar[k]->varattno == f->varattno && d->dvar[k]->varattno == v->varattno)
			return true;
	if (d->nkeys == SIFT_STAR_MAX_KEYS || !sift_agg_key_types_agree(f->vartype, v->vartype, inputcollid))
		return false;
	d->fvar[d->nkeys] = f;
	d->dvar[d->nkeys++] = v;
	return true;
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

/* the equalities the planner made equivalences of the query: every class that has a member of the fact table and one of a dimension joins them; a class that joins dimensions without the fact table, or has a computed member, is not ours */
static bool
equivalence_keys(PlannerInfo *root, Relids base, Index fact, StarDim *dims, int nd)
{
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		const Var  *fvar = NULL;
		Relids		rels = NULL;
		bool		computed = false;

		if (ec->ec_has_const || ec->ec_has_volatile || ec->ec_broken || !sift_agg_ec_equates(ec))
			continue;
		foreach_node(EquivalenceMember, em, ec->ec_members)
		{
			const Var  *v = sift_agg_plain_var((Node *) em->em_expr);
			Relids		vr = bms_intersect(pull_varnos(root, (Node *) em->em_expr), base);

			if (em->em_is_child)
				continue;
			rels = bms_add_members(rels, vr);
			computed |= v == NULL && !bms_is_empty(vr);
			if (v != NULL && v->varno == fact && fvar == NULL)
				fvar = v;
		}
		if (bms_membership(rels) != BMS_MULTIPLE)
			continue;
		if (computed || fvar == NULL || !sift_agg_std_ec_ops(ec))
			return false;
		foreach_node(EquivalenceMember, em, ec->ec_members)
		{
			const Var  *v = sift_agg_plain_var((Node *) em->em_expr);
			const int	d = v != NULL && !em->em_is_child ? dim_of(dims, nd, v->varno) : -1;

			if (d >= 0 && !dims[d].left && !add_key(&dims[d], fvar, v, ec->ec_collation))
				return false;
		}
	}
	return true;
}

/* an ON clause of a left join, or a clause of an inner one the planner did not make an equivalence of: the equality of a column of the fact table and one of a dimension */
static bool
clause_key(RestrictInfo *ri, Index fact, StarDim *dims, int nd)
{
	const OpExpr *op = (const OpExpr *) ri->clause;
	const Var  *a,
			   *b;
	int			d;

	if (ri->is_clone)
		return true;
	if (!IsA(ri->clause, OpExpr) || list_length(op->args) != 2 || op->opno >= FirstNormalObjectId ||
		!(op_hashjoinable(op->opno, exprType(linitial(op->args))) ||
		  (date_ts_pair(exprType(linitial(op->args)), exprType(lsecond(op->args))) &&
		   op_mergejoinable(op->opno, exprType(linitial(op->args))))))
		return false;
	a = sift_agg_plain_var(linitial(op->args));
	b = sift_agg_plain_var(lsecond(op->args));
	if (a == NULL || b == NULL)
		return false;
	if (b->varno == fact)
	{
		const Var  *t = a;

		a = b;
		b = t;
	}
	d = a->varno == fact ? dim_of(dims, nd, b->varno) : -1;
	return d >= 0 && ri->is_pushed_down != dims[d].left && add_key(&dims[d], a, b, op->inputcollid);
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

static bool
join_clause_keys(PlannerInfo *root, Relids base, Index fact, StarDim *dims, int nd)
{
	const RestrictInfo *stack[SEEN_STACK] = {0};
	const RestrictInfo **seen = stack;
	uint32		cap = SEEN_STACK;
	int			total = 0,
				r = -1;
	bool		ok = true;

	while ((r = bms_next_member(base, r)) >= 0)
		total += list_length(root->simple_rel_array[r]->joininfo);
	if (total * 2 > SEEN_STACK)
	{
		cap = pg_nextpower2_32(total * 2);
		seen = palloc0(cap * sizeof(*seen));
	}
	for (r = -1; ok && (r = bms_next_member(base, r)) >= 0;)
		foreach_node(RestrictInfo, ri, root->simple_rel_array[r]->joininfo)
			if (seen_add(seen, cap, ri) && !clause_key(ri, fact, dims, nd))
			{
				ok = false;
				break;
			}
	if (seen != stack)
		pfree(seen);
	return ok;
}

/* every special join of the query is a left join of one dimension */
static bool
joins_ok(PlannerInfo *root, StarDim *dims, int nd)
{
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
	{
		int			d;

		if (sj->jointype != JOIN_LEFT || bms_membership(sj->syn_righthand) != BMS_SINGLETON)
			return false;
		d = dim_of(dims, nd, bms_singleton_member(sj->syn_righthand));
		if (d < 0)
			return false;
		dims[d].left = true;
	}
	return true;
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

static bool
dim_rel_readable(PlannerInfo *root, RelOptInfo *rel, bool *limited)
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
static double
dim_hash_bytes(const RelOptInfo *rel)
{
	return rel->rows * (rel->reltarget->width + 48.0);
}

/* the table of a dimension can be read into the scan, whatever its size */
bool
sift_agg_dim_rel_readable(PlannerInfo *root, RelOptInfo *rel)
{
	bool		limited = false;

	return dim_rel_readable(root, rel, &limited);
}

/* the table of one of ndims dimensions fits the share the node reads it into (sift_agg_star_budget) */
bool
sift_agg_dim_rel_ok(PlannerInfo *root, RelOptInfo *rel, int ndims)
{
	const uint64 budget = sift_agg_star_budget(ndims);
	bool		limited = false;

	return dim_rel_readable(root, rel, &limited) && dim_hash_bytes(rel) * (limited ? 2 : 1) <= (double) budget;
}

/* ... or is one the node reads again in chunks when it does not (agg/star/run.h), the same rows at every read: a dimension of the mode, with a condition on its pairs or not */
bool
sift_agg_dim_rel_passes(PlannerInfo *root, RelOptInfo *rel, int ndims, SiftAggJoinMode mode, bool on_pairs)
{
	bool		limited = false;

	return sift_agg_dim_rel_ok(root, rel, ndims) || (dim_rel_readable(root, rel, &limited) && !limited && sift_star_chunks(mode, on_pairs));
}

static int64
key_int(Oid typid, Datum v)
{
	switch (typid)
	{
		case INT2OID:
			return DatumGetInt16(v);
		case INT4OID:
		case DATEOID:
			return DatumGetInt32(v);
		default:
			return DatumGetInt64(v);
	}
}

/* the values the one integer key of the dimension spans when its statistics say the rows of the table have different keys: those of its histogram and most common values (0: not known) */
static double
key_span(PlannerInfo *root, const StarDim *d)
{
	const Var  *v = d->dvar[0];
	const int	kinds[] = {STATISTIC_KIND_HISTOGRAM, STATISTIC_KIND_MCV};
	VariableStatData vd;
	bool		isdefault = false;
	int64		lo = PG_INT64_MAX,
				hi = PG_INT64_MIN;

	if (d->nkeys != 1 || d->rel->reloptkind != RELOPT_BASEREL || d->rel->rtekind != RTE_RELATION ||
		d->fvar[0]->vartype != d->dvar[0]->vartype ||
		(v->vartype != INT2OID && v->vartype != INT4OID && v->vartype != INT8OID && v->vartype != DATEOID))
		return 0;
	examine_variable(root, (Node *) v, 0, &vd);
	if (HeapTupleIsValid(vd.statsTuple) && vd.rel != NULL && (vd.isunique || (get_variable_numdistinct(&vd, &isdefault) >= vd.rel->tuples && !isdefault)))
		for (int i = 0; i < lengthof(kinds); i++)
		{
			AttStatsSlot slot;

			if (!get_attstatsslot(&slot, vd.statsTuple, kinds[i], InvalidOid, ATTSTATSSLOT_VALUES))
				continue;
			for (int j = 0; j < slot.nvalues; j++)
			{
				lo = Min(lo, key_int(v->vartype, slot.values[j]));
				hi = Max(hi, key_int(v->vartype, slot.values[j]));
			}
			free_attstatsslot(&slot);
		}
	ReleaseVariableStats(vd);
	return lo <= hi ? Max((double) hi - (double) lo + 1, d->rel->rows) : 0;
}

/* the table of the dimension fits the budget: in the dense form when its key allows it (agg/star/dense.h), else in the hash form */
static bool
dim_fits(PlannerInfo *root, StarDim *d, uint64 budget)
{
	Oid			ptypes[SIFT_STAR_MAX_PAY];
	int			npay = 0;
	double		bytes = dim_hash_bytes(d->rel);

	d->span = key_span(root, d);
	foreach_ptr(Node, n, d->rel->reltarget->exprs)
		if (npay < SIFT_STAR_MAX_PAY && !(IsA(n, Var) && ((const Var *) n)->varattno == d->dvar[0]->varattno))
			ptypes[npay++] = exprType(n);
	if (d->span > 0)
	{
		const double dense = sift_agg_star_dim_bytes(d->left ? SAGG_J_LEFT_EQUI : SAGG_J_INNER_EQUI, d->dvar[0]->vartype, ptypes, npay, d->rel->rows, d->rel->reltarget->width, d->span, budget);

		d->sparse = dense < 0;
		if (dense >= 0)
			bytes = Min(bytes, dense);
		else
			d->span = 0;
	}
	return bytes * (d->limited ? 2 : 1) <= (double) budget;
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

static bool
seed_dims(AggPlan *p, StarDim *dims, int nd)
{
	SiftAggExt  *x = p->xseed != NULL ? p->xseed : sift_agg_ext_new();

	x->ndims = nd;
	for (int d = 0; d < nd; d++)
	{
		SiftAggXDim *xd = &x->dim[d];

		xd->mode = dims[d].left ? SAGG_J_LEFT_EQUI : SAGG_J_INNER_EQUI;
		xd->nkeys = dims[d].nkeys;
		for (int k = 0; k < xd->nkeys; k++)
		{
			SiftAggCol	col;

			if (!sift_agg_plan_read_column(p, (const Expr *) dims[d].fvar[k], false, &col) || !sift_agg_key_type_ok(col.typid) ||
				!sift_agg_in_target(dims[d].rel, dims[d].dvar[k]))
				return false;
			xd->fatt[k] = col.attno;
			xd->ftype[k] = col.typid;
			xd->ktype[k] = dims[d].dvar[k]->vartype;
			xd->kcol[k] = dims[d].dvar[k]->varattno;
		}
		xd->span = dims[d].span;
		xd->sparse = dims[d].sparse;
		p->dim_rels = lappend(p->dim_rels, dims[d].rel);
	}
	p->xseed = x;
	return true;
}

/* what the join is for: the groups of an aggregate, or the best K rows of the join (topk > 0) */
typedef struct StarGoal
{
	GroupPathExtraData *extra;
	List	   *group_exprs;
	uint32		topk;
	double	   *charge;			/* what each fact relation's probes are charged for the lookups PostgreSQL guesses (sift_agg_lookup_paths), by relid; NULL: nothing */
	Relids		cut;			/* sift_agg_join_cut_rels */
} StarGoal;

/* the statement compiled against the fact index and the dimensions seeded in it */
static bool
star_compile(AggPlan *p, const StarGoal *goal)
{
	if (goal->topk > 0)
		return sift_agg_rows_compile(p, goal->topk);
	return sift_agg_compile_on(p, goal->extra, goal->group_exprs);
}

static void
star_add(AggPlan *p, const StarGoal *goal, double input_rows, List *children, Cost startup, Cost total)
{
	if (goal->topk > 0)
	{
		sift_agg_scope_route_attach(p);
		sift_agg_rows_add(p, goal->topk, input_rows, input_rows, sift_agg_plan_rows_scan_price(p, input_rows), children, startup, total);
	}
	else
		sift_agg_add_join_path(p, goal->group_exprs, sift_agg_having(goal->extra), children, startup, total, input_rows);
}

/* the statement, its dimensions and what the join of them to the fact makes of its input */
typedef struct StarStmt
{
	StarDim    *dims;
	int			nd;
	const StarGoal *goal;
	double		input_rows;
	double		lift_rows;		/* AggPlan.lift_rows */
} StarStmt;

/* the tests of the elements of the fact's arrays among its quals and FILTERs make each row of it one pair of the scan of an unnest, which probes the dimensions (not a sift_table's pipe of rows) */
static bool
star_compile_fn(AggPlan *p, const void *arg)
{
	const StarStmt *s = arg;
	const bool	tests = s->goal->topk == 0 && !p->is_table && sift_agg_unnest_exists_seed(p, s->goal->extra);

	return seed_dims(p, s->dims, s->nd) && (tests ? sift_agg_unnest_exists_compile(p, s->goal->extra, s->goal->group_exprs) : star_compile(p, s->goal));
}

/* the fewest rows an inner dimension keyed on the lead key of the index keeps of the fact (agg/cost/card.h sift_agg_join_key_share) */
static void
key_prune(AggPlan *p, const StarDim *dims, int nd)
{
	p->spec.key_share = 1.0;
	p->spec.key_runs = 0;
	for (int d = 0; d < nd && p->index != NULL; d++)
	{
		double		keys = 0;
		const double share = dims[d].left || dims[d].nkeys != 1 ? 1.0 :
			sift_agg_join_key_share(p->root, p->rel, p->index, dims[d].fvar[0], dims[d].rel, dims[d].dvar[0], &keys);

		if (share < p->spec.key_share)
		{
			p->spec.key_share = share;
			p->spec.key_runs = keys;
		}
	}
}

static void
star_add_fn(AggPlan *p, const void *arg)
{
	const StarStmt *s = arg;
	List	   *children = NIL;
	Cost		xs = 0,
				xt = 0;

	for (int d = 0; d < s->nd; d++)
	{
		Path	   *child = s->dims[d].path;
		const bool	found = !p->is_table && sift_agg_found_planned(p->root, p->ops, p->relid, p->spec.ext, d, child);
		const bool	dense = s->dims[d].span > 0;

		children = lappend(children, child);
		xs += found ? 0 : sift_agg_dim_cost(child);
		xt += (found ? 0 : sift_agg_dim_cost(child) + child->rows * cpu_operator_cost * (dense ? SIFT_STAR_DENSE_LOAD_OPS : SIFT_STAR_LOAD_OPS)) +
			s->input_rows * cpu_operator_cost * (dense ? SIFT_STAR_DENSE_PROBE_OPS : SIFT_STAR_PROBE_OPS);
	}
	p->lift_rows = s->lift_rows;
	key_prune(p, s->dims, s->nd);
	star_add(p, s->goal, s->input_rows, children, xs, xt + (p->xseed->row_tests ? sift_agg_unnest_exists_cost(p) : 0));
}

/* the plan each dimension is read with: its cheapest, or the one that probes it by the constant keys of the fact table's filter */
static void
plan_dims(PlannerInfo *root, const RelOptInfo *fact, StarDim *dims, int nd)
{
	for (int d = 0; d < nd; d++)
	{
		AttrNumber	probe_attno[SIFT_STAR_MAX_KEYS];

		for (int k = 0; k < dims[d].nkeys; k++)
			probe_attno[k] = dims[d].fvar[k]->varattno;
		dims[d].path = sift_agg_dim_path(root, fact, dims[d].rel, dims[d].left ? SAGG_J_LEFT_EQUI : SAGG_J_INNER_EQUI, dims[d].nkeys, probe_attno, dims[d].dvar);
	}
}

/* How many times more keys than PostgreSQL counts the inner dimensions pass to the fact (sift_agg_lookups_guess) */
static double
guessed_keys(PlannerInfo *root, RelOptInfo *fact, const StarDim *dims, int nd, double input_rows)
{
	AttrNumber	atts[SIFT_STAR_MAX_DIMS];
	RelOptInfo *rels[SIFT_STAR_MAX_DIMS];

	for (int d = 0; d < nd; d++)
	{
		atts[d] = dims[d].left || dims[d].nkeys != 1 ? 0 : dims[d].fvar[0]->varattno;
		rels[d] = dims[d].rel;
	}
	return sift_agg_lookups_guess(root, fact, atts, rels, nd, input_rows);
}

/* an index of the fact may answer a lookup by the flags of its connection to the table of the lookup, which then reads nothing of it (agg/join/found.h) */
static bool
fact_connects(const RelOptInfo *fact)
{
	if (fact->part_scheme != NULL)
		return true;
	foreach_ptr(IndexOptInfo, ix, fact->indexlist)
	{
		const SiftStoreOps *ops = sift_store_ops_for_oid(ix->indexoid, false);

		if (ops != NULL && ops->conn != NULL)
			return true;
	}
	return false;
}

/*
 * a plan of the output already costs no more than a star of this fact pays to read its lookups alone, before and in all, and gives the order the statement wants: no path of the star can win.
 * A forced star is priced below its reads, a disabled plan does not compete on cost, and a fact that may answer a lookup by its flags (or a partitioned fact, whose leaves may) reads none for sure.
 */
static bool
dims_dominated(PlannerInfo *root, const RelOptInfo *fact, const StarDim *dims, int nd, const RelOptInfo *output_rel)
{
	Cost		reads = 0;

	if (sift_agg_force || fact_connects(fact))
		return false;
	for (int d = 0; d < nd; d++)
		reads += sift_agg_dim_cost(dims[d].path);
	foreach_ptr(Path, p, output_rel->pathlist)
		if (
#if PG_VERSION_NUM >= 180000
			p->disabled_nodes == 0 &&
#endif
			p->total_cost <= reads && pathkeys_contained_in(root->query_pathkeys, p->pathkeys))
			return true;
	return false;
}

static void
try_fact(PlannerInfo *root, RelOptInfo *input_rel, Relids base, RelOptInfo *output_rel, RelOptInfo *fact, const StarGoal *goal)
{
	StarDim		dims[SIFT_STAR_MAX_DIMS] = {0};
	const int	nd = bms_num_members(base) - 1;
	const uint64 budget = sift_agg_star_budget(nd);
	StarStmt	stmt = {dims, nd, goal, input_rel->rows};
	double		guess;
	int			n = 0,
				r = -1;

	if (!sift_agg_join_fact_ok(root, fact))
		return;
	while ((r = bms_next_member(base, r)) >= 0)
	{
		RelOptInfo *rel = root->simple_rel_array[r];

		if (rel == fact)
			continue;
		if (!dim_rel_readable(root, rel, &dims[n].limited))
			return;
		dims[n++].rel = rel;
	}
	if (!joins_ok(root, dims, nd) || !equivalence_keys(root, base, fact->relid, dims, nd) || !join_clause_keys(root, base, fact->relid, dims, nd))
		return;
	if (sift_agg_join_fact_probed_raises(root, output_rel, goal->cut, fact))
		return;
	for (int d = 0; d < nd; d++)
		if (dims[d].nkeys == 0 || sift_agg_join_dim_quals_raise(root, dims[d].rel->relids))
			return;
		else if (!dim_fits(root, &dims[d], budget))
		{
			if (dims[d].limited)
				sift_agg_arm_refused_by("single", AGG_REFUSE_JOIN, psprintf("a limited lookup table (%.0f rows) passes its share of work_mem", dims[d].rel->rows));
			return;
		}
	plan_dims(root, fact, dims, nd);
	guess = guessed_keys(root, fact, dims, nd, input_rel->rows);
	if (goal->charge != NULL)
		sift_agg_charge_probes(fact, guess, &goal->charge[fact->relid], output_rel);
	stmt.lift_rows = guess > 1.0 ? input_rel->rows * guess : 0;
	if (!dims_dominated(root, fact, dims, nd, output_rel))
		sift_agg_fact_paths(root, fact, output_rel, star_compile_fn, star_add_fn, &stmt);
}

/* larger tables first: a smaller one is the fact only when the larger ones are read into lookups, which the plans of a larger fact rarely lose to (dims_dominated) */
static int
by_tuples_desc(const ListCell *a, const ListCell *b)
{
	const RelOptInfo *x = lfirst(a),
			   *y = lfirst(b);

	return x->tuples != y->tuples ? (x->tuples > y->tuples ? -1 : 1) : (int) x->relid - (int) y->relid;
}

/* an outer join of the statement may null the rows of rels */
static bool
outer_nullable(const PlannerInfo *root, Relids rels)
{
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
		if ((sj->jointype != JOIN_SEMI && bms_overlap(rels, sj->syn_righthand)) || (sj->jointype == JOIN_FULL && bms_overlap(rels, sj->syn_lefthand)))
			return true;
	return false;
}

/*
 * the placeholders of a sub-select pulled up under grouping sets the star reads: one of a bare column no join nulls is that column wherever it is read, one of an expression no outer join can
 * null is the expression the star computes for its key or argument; one the join can null is evaluated where the star does not read it
 */
static bool
placeholders_ok(const PlannerInfo *root)
{
	foreach_node(PlaceHolderInfo, phi, root->placeholder_list)
		if (sift_agg_plain_var((const Node *) phi->ph_var) == NULL && outer_nullable(root, phi->ph_eval_at))
			return false;
	return true;
}

static void
try_facts(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, const StarGoal *goal)
{
	Relids		base = sift_agg_plan_base_relids(root, input_rel);
	const int	nrels = bms_num_members(base);
	int			r = -1;
	List	   *facts = NIL;

	if (nrels < 2 || nrels > 1 + SIFT_STAR_MAX_DIMS || root->hasLateralRTEs || !placeholders_ok(root))
		return;
	while ((r = bms_next_member(base, r)) >= 0)
		facts = lappend(facts, root->simple_rel_array[r]);
	list_sort(facts, by_tuples_desc);
	foreach_ptr(RelOptInfo, fact, facts)
		try_fact(root, input_rel, base, output_rel, fact, goal);
	list_free(facts);
}

void
sift_agg_star_upper_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs, double *charge, Relids cut)
{
	const StarGoal goal = {.extra = extra,.group_exprs = group_exprs,.charge = charge,.cut = cut};
	const int	nrels = bms_num_members(sift_agg_plan_base_relids(root, input_rel));

	if (!sift_agg_plan_query_ok(root, output_rel))
		return;
	if (nrels > 1 + SIFT_STAR_MAX_DIMS + root->hasLateralRTEs)
		sift_agg_arm_refused_by("single", AGG_REFUSE_JOIN, psprintf("%d tables, the fact table and up to %d it looks up", nrels, SIFT_STAR_MAX_DIMS));
	try_facts(root, input_rel, output_rel, &goal);
}

void
sift_agg_star_rows_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, uint32 k, Relids cut)
{
	const StarGoal goal = {.topk = k,.cut = cut};

	try_facts(root, input_rel, output_rel, &goal);
}

/*
 * e is a key or argument of the joined rows: an expression of columns of the fact table, of the element of its unnest and of the dimensions, which PostgreSQL's evaluator computes after the last
 * dimension on the values each joined row has (the NULLs of the unmatched side of an outer join too). col is its column, a slot of the pipe after the payload of the dimensions
 */
bool
sift_agg_star_joined_col(AggPlan *p, Expr *e, bool key, SiftAggCol *out)
{
	SiftAggExt  *x = p->spec.ext;
	const Oid	restype = getBaseType(exprType((Node *) e));
	Node	   *je;

	if (!sift_agg_ext_piped(x) ||
		((p->derive_raises || (x->jexpr != NIL && agg_node_may_raise((Node *) x->jexpr)) ||
		  sift_agg_gen_raises(p->spec.gen_written)) && agg_node_may_raise((Node *) e)) ||
		!sift_agg_pgexpr_plan_ok(p->root, (Expr *) sift_agg_placeholder_above_join((Node *) e)) || !contain_var_clause((Node *) e) ||
		!(sift_agg_type_native(restype) || (key && sift_agg_type_generic(restype) && sift_genkey_supported(restype))))
		return false;
	if ((je = sift_agg_pair_expr(p, (Node *) e)) == NULL)
		return false;
	x->jexpr = lappend(x->jexpr, je);
	*out = (SiftAggCol) {.typid = restype,.scale = sift_agg_type_native(restype) ? 0 : SIFT_AGG_SCALE_DATUM,.src = SAGG_SRC_DIM,.dim = SIFT_AGG_JOINED_DIM,
	.slot = list_length(x->jexpr) - 1,.collid = exprCollation((Node *) e)};
	return true;
}

/* the column of the index an inner join probes key column v of dimension xd with: equal to it on every row the join keeps, of the same type, and one whose equal values are the same value (an integer, a date, a timestamp), so the scan reads it in place of the dimension's */
static bool
probing_col(const SiftAggXDim *xd, const Var *v, Index varno, SiftAggCol *out)
{
	const SiftAggClass cls = sift_agg_class(v->vartype);

	if (xd->mode != SAGG_J_INNER_EQUI || (cls != SAGG_C_I32 && cls != SAGG_C_I64) || v->vartype == NUMERICOID)
		return false;
	for (int k = 0; k < xd->nkeys; k++)
		if (xd->kcol[k] == v->varattno && xd->kvarno[k] == varno && xd->fsrc[k] == SAGG_SRC_ATTR && xd->kx[k] == 0 && xd->kres[k] == 0 &&
			!((xd->null_safe >> k) & 1) && xd->ftype[k] == v->vartype && xd->ktype[k] == v->vartype)
		{
			*out = (SiftAggCol) {.attno = xd->fatt[k],.typid = v->vartype,.src = SAGG_SRC_ATTR};
			return true;
		}
	return false;
}

bool
sift_agg_star_column(AggPlan *p, const Expr *e, SiftAggCol *out)
{
	const Var  *v = sift_agg_plain_var((const Node *) e);
	SiftAggExt  *x = p->spec.ext;
	int			d = -1,
				c;
	SiftAggXDim *xd;
	Index		varno;

	if (v != NULL && sift_agg_series_column(p, v, out))
		return true;
	if (x == NULL || x->ndims == 0 || v == NULL || get_typlen(v->vartype) == -2)
		return false;
	for (int i = 0; i < x->ndims; i++)
		if (bms_is_member(v->varno, ((RelOptInfo *) list_nth(p->dim_rels, i))->relids))
			d = i;
	if (d < 0 || !sift_agg_in_target(list_nth(p->dim_rels, d), v))
		return false;
	xd = &x->dim[d];
	varno = ((RelOptInfo *) list_nth(p->dim_rels, d))->relid == 0 ? v->varno : 0;
	if (probing_col(xd, v, varno, out))
		return true;
	for (c = 0; c < xd->npay && (xd->pcol[c] != v->varattno || xd->pvarno[c] != varno); c++)
		;
	if (c == xd->npay)
	{
		if (c == SIFT_STAR_MAX_PAY)
			return false;
		xd->pcol[c] = v->varattno;
		xd->ptype[c] = v->vartype;
		xd->pvarno[c] = varno;
		xd->npay++;
	}
	*out = (SiftAggCol) {.typid = v->vartype,.scale = sift_agg_type_native(v->vartype) ? 0 : SIFT_AGG_SCALE_DATUM,.src = SAGG_SRC_DIM,.dim = d,.slot = c};
	return true;
}
