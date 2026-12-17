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
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"
#include "utils/typcache.h"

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
#include "agg/join/shape.h"
#include "agg/jsonb_check.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/settings.h"
#include "agg/source_rel.h"
#include "agg/star/run.h"
#include "agg/unique_key.h"

typedef struct StarDim
{
	RelOptInfo *rel;
	Path	   *path;			/* the plan the node reads it with */
	bool		left;			/* the right side of a left join of the query */
	bool		limited;		/* a sub-select with LIMIT or OFFSET: it must fit twice over (sift_agg_dim_rel_readable_lim) */
	double		span;			/* SiftAggXDim.span */
	bool		sparse;			/* SiftAggXDim.sparse */
	uint32		guard_dims;
	uint32		guard_any_row;
	int			nkeys;
	const Var  *fvar[SIFT_STAR_MAX_KEYS];
	const Var  *dvar[SIFT_STAR_MAX_KEYS];
	Oid			kopno[SIFT_STAR_MAX_KEYS];
	Oid			kcoll[SIFT_STAR_MAX_KEYS];
} StarDim;

static int
dim_of(const StarDim *dims, int nd, Index rti)
{
	for (int i = 0; i < nd; i++)
		if (dims[i].rel->relid == rti)
			return i;
	return -1;
}

static bool
add_key(StarDim *d, const Var *f, const Var *v, Oid opno, Oid inputcollid)
{
	for (int k = 0; k < d->nkeys; k++)
		if (d->fvar[k]->varattno == f->varattno && d->dvar[k]->varattno == v->varattno)
			return true;
	if (d->nkeys == SIFT_STAR_MAX_KEYS || !sift_agg_key_types_agree(f->vartype, v->vartype, inputcollid))
		return false;
	d->fvar[d->nkeys] = f;
	d->dvar[d->nkeys] = v;
	d->kopno[d->nkeys] = opno;
	d->kcoll[d->nkeys++] = inputcollid;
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

			if (d >= 0 && !dims[d].left &&
				!add_key(&dims[d], fvar, v, lookup_type_cache(v->vartype, TYPECACHE_EQ_OPR)->eq_opr, ec->ec_collation))
				return false;
		}
	}
	return true;
}

typedef struct StarClauseKeyCtx
{
	Index		fact;
	StarDim    *dims;
	int			nd;
} StarClauseKeyCtx;

/* an ON clause of a left join, or a clause of an inner one the planner did not make an equivalence of: the equality of a column of the fact table and one of a dimension */
static bool
clause_key(RestrictInfo *ri, void *arg)
{
	const StarClauseKeyCtx *ctx = arg;
	const OpExpr *op;
	const Var  *a,
			   *b;
	int			d;

	if (ri->is_clone)
		return true;
	if ((op = sift_agg_join_key_op(ri, NULL)) == NULL)
		return false;
	a = sift_agg_plain_var(linitial(op->args));
	b = sift_agg_plain_var(lsecond(op->args));
	if (a == NULL || b == NULL)
		return false;
	if (b->varno == ctx->fact)
	{
		const Var  *t = a;

		a = b;
		b = t;
	}
	d = a->varno == ctx->fact ? dim_of(ctx->dims, ctx->nd, b->varno) : -1;
	return d >= 0 && ri->is_pushed_down != ctx->dims[d].left &&
		(!ctx->dims[d].left || !bms_is_member(b->varno, ri->outer_relids)) &&
		add_key(&ctx->dims[d], a, b, op->opno, op->inputcollid);
}

static bool
join_clause_keys(PlannerInfo *root, Relids base, Index fact, StarDim *dims, int nd)
{
	StarClauseKeyCtx ctx = {fact, dims, nd};

	return sift_agg_join_for_clauses(root, base, clause_key, &ctx);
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

/* the table of the dimension fits the budget: in the dense form when its key allows it (agg/star/dense.h), else in the hash form */
static bool
dim_fits(PlannerInfo *root, StarDim *d, uint64 budget)
{
	const double bytes = sift_agg_dim_dense_bytes(root, d->rel, d->left ? SAGG_J_LEFT_EQUI : SAGG_J_INNER_EQUI,
												  d->nkeys, d->dvar[0], d->fvar[0]->vartype, budget, &d->span, &d->sparse);

	return bytes * (d->limited ? 2 : 1) <= (double) budget;
}

static bool
seed_dims(AggPlan *p, StarDim *dims, int nd)
{
	SiftAggExt  *x = p->xseed != NULL ? p->xseed : sift_agg_ext_new();

	x->ndims = nd;
	p->ext_no_fanout = true;
	for (int d = 0; d < nd; d++)
	{
		SiftAggXDim *xd = &x->dim[d];
		SiftAggKey	keys[SIFT_STAR_MAX_KEYS];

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
			keys[k] = (SiftAggKey) {.expr = (const Node *) dims[d].dvar[k],.opno = dims[d].kopno[k],.collid = dims[d].kcoll[k]};
		}
		p->ext_no_fanout &= dims[d].rel->relid != 0 && bms_membership(dims[d].rel->relids) == BMS_SINGLETON &&
			sift_agg_rel_unique_on(dims[d].rel, dims[d].nkeys, keys);
		xd->span = dims[d].span;
		xd->sparse = dims[d].sparse;
		xd->guard_dims = dims[d].guard_dims;
		xd->guard_any_row = dims[d].guard_any_row;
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
		sift_agg_scope_route_attach(p);
	sift_agg_join_add_result(p, goal->topk, goal->extra, goal->group_exprs, children, startup, total, input_rows);
}

/* the statement, its dimensions and what the join of them to the fact makes of its input */
typedef struct StarStmt
{
	StarDim    *dims;
	int			nd;
	const StarGoal *goal;
	RelOptInfo *input_rel;
	double		input_rows;
	double		lift_rows;		/* AggPlan.lift_rows */
	SiftAggEmptyReads empty_reads;
	uint32		dim_empty_none;
	bool		cut_equi_only;
} StarStmt;

/* the tests of the elements of the fact's arrays among its quals and FILTERs make each row of it one pair of the scan of an unnest, which probes the dimensions (not a sift_table's pipe of rows) */
static bool
star_compile_fn(AggPlan *p, const void *arg)
{
	const StarStmt *s = arg;
	const bool	allow_tests = s->goal->topk == 0 || (p->ops->order != NULL &&
		(p->ops->order->rows_serves & SIFT_ROWS_MORSELS) != 0 && p->ops->jsonb != NULL && p->ops->jsonb->unnest_raise_rows);
	const bool	tests = allow_tests && !p->is_table && sift_agg_unnest_exists_seed(p, s->goal->extra);
	bool		compiled;

	if (s->cut_equi_only && (p->ops->jsonb == NULL || !p->ops->jsonb->unnest_raise_rows))
		return false;
	p->pg_input = s->input_rel;
	p->check_path_avg = p->ops->zone != NULL && p->ops->jsonb != NULL && p->ops->jsonb->float8_paths_bounded != NULL;
	compiled = seed_dims(p, s->dims, s->nd) &&
		(tests && s->goal->topk == 0 ? sift_agg_unnest_exists_compile(p, s->goal->extra, s->goal->group_exprs) :
		 star_compile(p, s->goal) && (!tests || sift_agg_unnest_ready(p)));
	if (compiled && s->cut_equi_only && p->spec.indexqual != NIL &&
		agg_planned_qual_may_raise(p->root, sift_agg_strip_safe_json_casts(p, (Node *) p->spec.indexqual)))
		return false;
	if (compiled)
	{
		p->xseed->cut_equi_only = s->cut_equi_only;
		if (s->cut_equi_only)
			p->xseed->quals_first = false;
		p->xseed->empty_reads = s->empty_reads;
		p->xseed->dim_empty_none = s->dim_empty_none;
		p->xseed->first_quals = s->empty_reads == SAGG_EMPTY_FIRST ? sift_agg_join_first_quals(p->root, p->rel) : NIL;
	}
	return compiled;
}

/* the fewest rows an inner dimension keyed on the lead key of the index keeps of the fact (agg/cost/card.h sift_agg_join_key_share) */
static void
key_prune(AggPlan *p, const StarDim *dims, int nd)
{
	p->spec.key_share = 1.0;
	p->spec.key_runs = 0;
	for (int d = 0; d < nd && p->index != NULL; d++)
		if (!dims[d].left && dims[d].nkeys == 1)
			sift_agg_join_key_prune_one(p, dims[d].fvar[0], dims[d].rel, dims[d].dvar[0]);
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
		Path	   *child = sift_agg_dim_project_pexprs(p, d, s->dims[d].rel, s->dims[d].path);
		const bool	found = !p->is_table && sift_agg_found_planned(p->root, p->ops, p->relid, p->spec.ext, d, child);
		const bool	dense = s->dims[d].span > 0;

		children = lappend(children, child);
		xs += found ? 0 : sift_agg_dim_cost(p->root, child, p->rel);
		xt += (found ? 0 : sift_agg_dim_cost(p->root, child, p->rel) + child->rows * cpu_operator_cost * (dense ? SIFT_STAR_DENSE_LOAD_OPS : SIFT_STAR_LOAD_OPS)) +
			s->input_rows * cpu_operator_cost * (dense ? SIFT_STAR_DENSE_PROBE_OPS : SIFT_STAR_PROBE_OPS);
	}
	p->lift_rows = s->lift_rows;
	key_prune(p, s->dims, s->nd);
	if (s->goal->topk == 0)
		sift_agg_scope_route_price(p, s->input_rows);
	star_add(p, s->goal, s->input_rows, children, xs,
			 xt + (p->xseed->row_tests ? sift_agg_unnest_exists_cost(p) * (p->spec.key_share > 0.0 ? p->spec.key_share : 1.0) : 0));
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
		reads += sift_agg_dim_cost(root, dims[d].path, fact);
	foreach_ptr(Path, p, output_rel->pathlist)
		if (!sift_path_disabled(p) && !(sift_agg_arms_noted() && sift_agg_path_is_agg(p)) &&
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
	SiftAggGuardDim gdims[SIFT_STAR_MAX_DIMS];
	StarStmt	stmt = {dims, nd, goal, input_rel, input_rel->rows};
	Relids		none_rels;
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
		if (!sift_agg_dim_rel_readable_lim(root, rel, &dims[n].limited))
			return;
		dims[n++].rel = rel;
	}
	if (!joins_ok(root, dims, nd) || !equivalence_keys(root, base, fact->relid, dims, nd) || !join_clause_keys(root, base, fact->relid, dims, nd))
		return;
	{
		SiftAggJoinShape sh = {.fact = fact,.nd = nd};

		for (int d = 0; d < nd; d++)
		{
			sh.dim[d].rel = dims[d].rel;
			sh.dim[d].rels = dims[d].rel->relids;
			sh.dim[d].mode = dims[d].left ? SAGG_J_LEFT_EQUI : SAGG_J_INNER_EQUI;
			sh.dim[d].nkeys = dims[d].nkeys;
			for (int k = 0; k < dims[d].nkeys; k++)
			{
				sh.dim[d].key[k] = dims[d].dvar[k];
				sh.dim[d].probe[k] = (const Node *) dims[d].fvar[k];
				sh.dim[d].kopno[k] = dims[d].kopno[k];
				sh.dim[d].kcoll[k] = dims[d].kcoll[k];
			}
		}
		stmt.empty_reads = sift_agg_join_fact_empty_reads(root, output_rel, goal->cut, fact, &sh, &none_rels, &stmt.cut_equi_only);
	}
	if (stmt.empty_reads == SAGG_EMPTY_UNKNOWN)
		return;
	for (int rti = -1; (rti = bms_next_member(none_rels, rti)) >= 0;)
	{
		const int d = dim_of(dims, nd, rti);

		if (d < 0 || dims[d].left)
			return bms_free(none_rels);
		stmt.dim_empty_none |= UINT32_C(1) << d;
	}
	bms_free(none_rels);
	for (int d = 0; d < nd; d++)
	{
		gdims[d] = (SiftAggGuardDim) {
			.rels = dims[d].rel->relids,
			.mode = dims[d].left ? SAGG_J_LEFT_EQUI : SAGG_J_INNER_EQUI,
			.has_on = false,
			.nkeys = dims[d].nkeys
		};
		for (int k = 0; k < dims[d].nkeys; k++)
			gdims[d].keys[k] = (const Node *) dims[d].dvar[k];
	}
	for (int d = 0; d < nd; d++)
		if (dims[d].nkeys == 0 ||
			(sift_agg_join_dim_quals_raise(root, dims[d].rel->relids) &&
			 !sift_agg_join_dim_guards(root, output_rel, dims[d].rel->relids, gdims, nd, nd, &dims[d].guard_dims, &dims[d].guard_any_row)))
			return;
		else if (!dim_fits(root, &dims[d], budget))
		{
			if (dims[d].limited)
				sift_agg_arm_refused_by(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JOIN, psprintf("a limited lookup table (%.0f rows) passes its share of work_mem", dims[d].rel->rows));
			return;
		}
	plan_dims(root, fact, dims, nd);
	guess = guessed_keys(root, fact, dims, nd, input_rel->rows);
	stmt.lift_rows = sift_agg_join_charge_and_lift(fact, output_rel, guess, 0.0, input_rel->rows, goal->charge);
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

	if (nrels < 2 || nrels > 1 + SIFT_STAR_MAX_DIMS || root->hasLateralRTEs || root->hasPseudoConstantQuals || !placeholders_ok(root))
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
		sift_agg_arm_refused_by(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JOIN, psprintf("%d tables, the fact table and up to %d it looks up", nrels, SIFT_STAR_MAX_DIMS));
	try_facts(root, input_rel, output_rel, &goal);
}

void
sift_agg_star_rows_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, uint32 k, Relids cut)
{
	const StarGoal goal = {.topk = k,.cut = cut};

	try_facts(root, input_rel, output_rel, &goal);
}

typedef struct DimHoistCtx
{
	PlannerInfo *root;
	List	   *subparams;
	bool		has_subplan;
	bool		ok;
} DimHoistCtx;

static Node *resolve_dim_expr_mutator(Node *n, DimHoistCtx *c);

static Node *
resolve_dim_subplan(SubPlan *sp, DimHoistCtx *c)
{
	const int	prev_len = list_length(c->subparams);
	Node	   *out;

	if (!lut_subplan_ok(c->root, sp))
		return (c->ok = false), NULL;
	c->has_subplan = true;
	c->subparams = list_concat(c->subparams, list_copy(sp->paramIds));
	out = expression_tree_mutator((Node *) sp, resolve_dim_expr_mutator, c);
	c->subparams = list_truncate(c->subparams, prev_len);
	return out;
}

static Node *
resolve_dim_expr_mutator(Node *n, DimHoistCtx *c)
{
	if (n == NULL || !c->ok)
		return NULL;
	switch (nodeTag(n))
	{
		case T_AlternativeSubPlan:
			foreach_node(SubPlan, sp, ((const AlternativeSubPlan *) n)->subplans)
				if (lut_subplan_ok(c->root, sp))
					return resolve_dim_subplan(copyObject(sp), c);
			return (c->ok = false), NULL;
		case T_SubPlan:
			return resolve_dim_subplan((SubPlan *) n, c);
		case T_Param:
			{
				const Param *prm = (const Param *) n;

				if (prm->paramkind == PARAM_EXTERN ||
					(prm->paramkind == PARAM_EXEC &&
					 (list_member_int(c->subparams, prm->paramid) || initplan_ok(c->root, (Param *) prm))))
					return copyObject(n);
				c->ok = false;
				return NULL;
			}
		case T_Var:
			if (((const Var *) n)->varlevelsup != 0 || ((const Var *) n)->varattno <= 0)
			{
				c->ok = false;
				return NULL;
			}
			return copyObject(n);
		case T_SubLink:
		case T_Aggref:
		case T_WindowFunc:
		case T_GroupingFunc:
		case T_PlaceHolderVar:
		case T_CurrentOfExpr:
		case T_NextValueExpr:
		case T_Query:
			c->ok = false;
			return NULL;
		default:
			return expression_tree_mutator(n, resolve_dim_expr_mutator, c);
	}
}

/* True when n is guaranteed to evaluate to NULL if every Var in n is NULL. */
static bool
dim_expr_strict_on_nulls(const Node *n)
{
	const List *args;

	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	if (n == NULL)
		return false;
	if (IsA(n, Var))
		return true;
	args = IsA(n, FuncExpr) && func_strict(((const FuncExpr *) n)->funcid) ? ((const FuncExpr *) n)->args :
		IsA(n, OpExpr) && op_strict(((const OpExpr *) n)->opno) ? ((const OpExpr *) n)->args : NIL;
	foreach_ptr(Node, arg, args)
		if (dim_expr_strict_on_nulls(arg))
			return true;
	return false;
}

/* Restrict each Var's varnullingrels to joins inside dim_rel before projecting on dim_rel. */
static Node *
dim_var_nulling_mutator(Node *n, const RelOptInfo *dim_rel)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		v->varnullingrels = bms_intersect(v->varnullingrels, dim_rel->relids);
		return (Node *) v;
	}
	return expression_tree_mutator(n, dim_var_nulling_mutator, unconstify(RelOptInfo *, dim_rel));
}

/*
 * Hoist a safe dimension-only SubPlan expression (including hashed IN SubPlans) onto its
 * dimension's projection target so it evaluates once per dimension row instead of
 * per fact/map-expanded row, leaving plain expressions on x->jexpr to preserve Lookup Cache
 * and Shared Lookup Relations reuse.
 */
static bool
hoist_dim_expr(AggPlan *p, Expr *e, bool key, SiftAggCol *out)
{
	SiftAggExt *x = p->spec.ext;
	const Oid	restype = getBaseType(exprType((Node *) e));
	DimHoistCtx hc = {.root = p->root,.ok = true};
	Expr	   *resolved;
	List	   *vars;
	int			d = -1,
				c;
	SiftAggXDim *xd;

	if (x == NULL || x->ndims == 0 || p->root == NULL || get_typlen(restype) == -2 ||
		!contain_subplans((Node *) e) ||
		!(sift_agg_type_native(restype) || (key && sift_agg_type_generic(restype) && sift_genkey_supported(restype))) ||
		contain_volatile_functions((Node *) e) || expression_returns_set((Node *) e))
		return false;
	resolved = (Expr *) resolve_dim_expr_mutator((Node *) sift_agg_placeholder_above_join((Node *) e), &hc);
	list_free(hc.subparams);
	if (!hc.ok || !hc.has_subplan || resolved == NULL || agg_planned_expr_may_raise(p->root, (Node *) resolved))
		return false;
	vars = pull_var_clause((Node *) resolved, PVC_RECURSE_PLACEHOLDERS);
	if (vars == NIL)
		return false;
	foreach_ptr(Var, v, vars)
	{
		int			found = -1;

		for (int i = 0; i < x->ndims && i < list_length(p->dim_rels); i++)
			if (bms_is_member(v->varno, ((RelOptInfo *) list_nth(p->dim_rels, i))->relids))
			{
				found = i;
				break;
			}
		if (found < 0 || (d >= 0 && found != d) ||
			!sift_agg_in_target((const RelOptInfo *) list_nth(p->dim_rels, found), v))
		{
			list_free(vars);
			return false;
		}
		d = found;
	}
	list_free(vars);
	if (d < 0 || d >= x->ndims || (x->nmain > 0 && d >= x->nmain))
		return false;
	xd = &x->dim[d];
	if (xd->first_row || xd->probed ||
		(sift_star_keeps_fact(xd->mode) && !dim_expr_strict_on_nulls((const Node *) resolved)))
		return false;
	resolved = (Expr *) dim_var_nulling_mutator((Node *) resolved, (const RelOptInfo *) list_nth(p->dim_rels, d));
	for (c = 0; c < xd->npay; c++)
		if (p->dim_pexpr[d][c] != NULL && equal(p->dim_pexpr[d][c], resolved))
			break;
	if (c == xd->npay)
	{
		if (c == SIFT_STAR_MAX_PAY)
			return false;
		p->dim_pexpr[d][c] = resolved;
		xd->pcol[c] = InvalidAttrNumber;
		xd->ptype[c] = restype;
		xd->pvarno[c] = 0;
		xd->pres[c] = 0;
		xd->npay++;
	}
	*out = (SiftAggCol) {.typid = restype,.scale = sift_agg_type_native(restype) ? 0 : SIFT_AGG_SCALE_DATUM,
		.src = SAGG_SRC_DIM,.dim = d,.slot = c,.collid = exprCollation((Node *) resolved)};
	return true;
}

Path *
sift_agg_dim_project_pexprs(AggPlan *p, int d, RelOptInfo *dim_rel, Path *child)
{
	SiftAggExt *x = p->spec.ext;
	SiftAggXDim *xd;
	bool		any = false;
	PathTarget *target;
	ProjectionPath *proj;

	if (x == NULL || d < 0 || d >= x->ndims)
		return child;
	xd = &x->dim[d];
	for (int c = 0; c < xd->npay; c++)
		any |= p->dim_pexpr[d][c] != NULL;
	if (!any)
		return child;
	target = copy_pathtarget(child->pathtarget);
	for (int c = 0; c < xd->npay; c++)
		if (p->dim_pexpr[d][c] != NULL)
		{
			xd->pres[c] = list_length(target->exprs) + 1;
			add_column_to_pathtarget(target, copyObject(p->dim_pexpr[d][c]), 0);
		}
	set_pathtarget_cost_width(p->root, target);
	proj = create_projection_path(p->root, dim_rel, child, target);
	proj->path.parallel_safe = child->parallel_safe && is_parallel_safe(p->root, (Node *) target->exprs);
	return (Path *) proj;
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
	const bool	raises = p->root != NULL ? agg_planned_virtual_expr_may_raise(p->root, (Node *) e) : agg_node_may_raise((Node *) e);
	Node	   *je;

	if (hoist_dim_expr(p, e, key, out))
		return true;

	if (!sift_agg_ext_piped(x) ||
		((p->derive_raises || sift_agg_gen_raises(p->spec.gen_written)) && raises) ||
		!sift_agg_pgexpr_plan_ok(p->root, (Expr *) sift_agg_placeholder_above_join((Node *) e)) || !contain_var_clause((Node *) e) ||
		!(sift_agg_type_native(restype) || (key && sift_agg_type_generic(restype) && sift_genkey_supported(restype))))
		return false;
	if ((je = sift_agg_pair_expr(p, (Node *) e)) == NULL)
		return false;
	if (raises)
	{
		if (p->jexpr_order <= 0 || p->jexpr_order < p->jexpr_last_order)
			p->jexpr_unordered = true;
		p->jexpr_last_order = p->jexpr_order;
	}
	x->jexpr_row |= raises && x->jexpr != NIL &&
		(p->root != NULL ? agg_planned_virtual_expr_may_raise(p->root, (Node *) x->jexpr) : agg_node_may_raise((Node *) x->jexpr));
	x->jexpr = lappend(x->jexpr, je);
	*out = (SiftAggCol) {.typid = restype,.scale = sift_agg_type_native(restype) ? 0 : SIFT_AGG_SCALE_DATUM,.src = SAGG_SRC_DIM,.dim = SIFT_AGG_JOINED_DIM,
	.slot = list_length(x->jexpr) - 1,.collid = exprCollation((Node *) e)};
	return true;
}

SiftAggCompileSnap
sift_agg_compile_snap(const AggPlan *p)
{
	const SiftAggExt *x = p->spec.ext != NULL ? p->spec.ext : p->xseed;
	SiftAggCompileSnap s = {
		.nderive = p->spec.nderive,
		.derive_raises = p->derive_raises,
		.nfcols = p->spec.nfcols,
		.nfilters = p->spec.nfilters,
		.nfreg = sift_freg_count(p->freg),
		.npgexpr = list_length(p->spec.pgexpr),
		.njmembers = list_length(p->spec.jmembers),
		.jexpr_last_order = p->jexpr_last_order,
		.jexpr_unordered = p->jexpr_unordered,
		.heap_rows = p->heap_rows,
	};

	if (x != NULL)
	{
		s.njexpr = list_length(x->jexpr);
		s.jexpr_row = x->jexpr_row;
		s.nrcol = x->nrcol;
		s.elem = x->elem;
		s.elem_nnames = list_length(x->elem_names);
		s.nstreams = x->nstreams;
		for (int i = 0; i < x->nstreams; i++)
		{
			s.streams[i] = x->streams[i];
			s.stream_nnames[i] = i < list_length(x->stream_names) ? list_length((const List *) list_nth(x->stream_names, i)) : 0;
		}
		for (int d = 0; d < x->ndims; d++)
			s.npay[d] = x->dim[d].npay;
	}
	return s;
}

void
sift_agg_compile_restore(AggPlan *p, const SiftAggCompileSnap *s)
{
	SiftAggExt *x = p->spec.ext != NULL ? p->spec.ext : p->xseed;

	p->spec.nderive = s->nderive;
	p->derive_raises = s->derive_raises;
	p->spec.nfcols = s->nfcols;
	p->spec.nfilters = s->nfilters;
	p->spec.filter = list_truncate(p->spec.filter, s->nfilters);
	sift_freg_truncate(p->freg, s->nfreg);
	p->spec.pgexpr = list_truncate(p->spec.pgexpr, s->npgexpr);
	p->spec.jmembers = list_truncate(p->spec.jmembers, s->njmembers);
	p->jexpr_last_order = s->jexpr_last_order;
	p->jexpr_unordered = s->jexpr_unordered;
	p->heap_rows = s->heap_rows;
	if (x != NULL)
	{
		x->jexpr = list_truncate(x->jexpr, s->njexpr);
		x->jexpr_row = s->jexpr_row;
		x->nrcol = s->nrcol;
		x->elem = s->elem;
		x->elem_names = list_truncate(x->elem_names, s->elem_nnames);
		x->nstreams = s->nstreams;
		x->stream_names = list_truncate(x->stream_names, s->nstreams);
		for (int i = 0; i < s->nstreams; i++)
		{
			x->streams[i] = s->streams[i];
			if (i < list_length(x->stream_names))
				list_nth_cell(x->stream_names, i)->ptr_value =
					list_truncate((List *) list_nth(x->stream_names, i), s->stream_nnames[i]);
		}
		for (int d = 0; d < x->ndims; d++)
		{
			for (int c = s->npay[d]; c < x->dim[d].npay; c++)
				p->dim_pexpr[d][c] = NULL;
			x->dim[d].npay = s->npay[d];
		}
	}
}

int
sift_agg_group_key_resno(const PlannerInfo *root, int idx)
{
	const SortGroupClause *sgc;
	const TargetEntry *te;

	if (idx >= list_length(root->processed_groupClause))
		return 0;
	sgc = list_nth(root->processed_groupClause, idx);
	te = get_sortgroupref_tle(sgc->tleSortGroupRef, root->parse->targetList);
	return te != NULL ? te->resno : 0;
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
		p->dim_pexpr[d][c] = NULL;
		xd->pcol[c] = v->varattno;
		xd->ptype[c] = v->vartype;
		xd->pvarno[c] = varno;
		xd->pres[c] = 0;
		xd->npay++;
	}
	*out = (SiftAggCol) {.typid = v->vartype,.scale = sift_agg_type_native(v->vartype) ? 0 : SIFT_AGG_SCALE_DATUM,.src = SAGG_SRC_DIM,.dim = d,.slot = c};
	return true;
}
