#include "postgres.h"

#include "catalog/pg_class.h"
#include "catalog/pg_type_d.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/ruleutils.h"
#include "parser/parsetree.h"
#include "access/stratnum.h"

#include "agg/plan/index_advice.h"
#include "agg/plan/ast.h"
#include "col/api/journal.h"
#include "agg/cube.h"
#include "agg/plan/int.h"
#include "agg/stats.h"
#include "core/derived.h"
#include "col/scope/scope.h"
#include "core/compat.h"
#include "core/calendar.h"
#include "core/opclass.h"


static char *
advice_column(Relation base, AttrNumber att)
{
	const bool index = base->rd_rel->relkind == RELKIND_INDEX;
	const Oid   relid = index ? base->rd_index->indrelid : RelationGetRelid(base);

	if (att <= 0 || att > RelationGetDescr(base)->natts)
		return NULL;
	return get_attname(relid, index ? base->rd_index->indkey.values[att - 1] : att, true);
}

static void
append_item(StringInfo out, const char *item)
{
	if (out->len != 0)
		appendStringInfoString(out, ", ");
	appendStringInfoString(out, item);
}

static char *
qualified_relation(Oid oid)
{
	return quote_qualified_identifier(get_namespace_name(get_rel_namespace(oid)), get_rel_name(oid));
}

static const char *
trunc_unit(const SiftAggBin *bin)
{
	if (bin->origin != 0 || bin->status != SDB_OK)
		return NULL;
	switch (bin->stride_us)
	{
		case SIFT_DATEBIN_MINUTE: return "minute";
		case SIFT_DATEBIN_HOUR: return "hour";
		case SIFT_DATEBIN_DAY: return "day";
		case SIFT_DATEBIN_WEEK: return "week";
		case SIFT_DATEBIN_MONTH: return "month";
		case SIFT_DATEBIN_QUARTER: return "quarter";
		case SIFT_DATEBIN_YEAR: return "year";
	}
	return NULL;
}

typedef struct AdviceQual
{
	Relation base;
	bool remap;
	bool valid;
} AdviceQual;

static Node *
advice_qual(Node *node, void *arg)
{
	AdviceQual *q = arg;

	if (node == NULL)
		return NULL;
	if (IsA(node, Var))
	{
		Var *v = copyObject(castNode(Var, node));
		bool index = q->base->rd_index != NULL;
		int natts = RelationGetDescr(q->base)->natts;

		if (v->varlevelsup != 0 || v->varattno <= 0 || (q->remap && v->varattno > natts))
			q->valid = false;
		else if (q->remap && index)
			v->varattno = q->base->rd_index->indkey.values[v->varattno - 1];
		q->valid &= v->varattno > 0;
		v->varno = v->varnosyn = 1;
		v->varattnosyn = v->varattno;
		return (Node *) v;
	}
	if (IsA(node, Param) || IsA(node, SubPlan))
		q->valid = false;
	return expression_tree_mutator(node, advice_qual, q);
}

static char *
deparse_quals(Relation base, List *quals, List *context, bool remap)
{
	AdviceQual q = {.base = base,.remap = remap,.valid = true};
	Node *and = advice_qual((Node *) make_ands_explicit(quals), &q);

	return q.valid ? deparse_expression(and, context, false, false) : NULL;
}

char *
sift_agg_index_advice(Relation base, const SiftAggSpec *spec)
{
	const bool index = base->rd_rel->relkind == RELKIND_INDEX;
	const Oid   heapoid = index ? base->rd_index->indrelid : RelationGetRelid(base);
	StringInfoData keys;
	StringInfoData measures;
	char       *options;
	List       *context = deparse_context_for(get_rel_name(heapoid), heapoid);
	const char *where = "";

	if (spec->ext != NULL)
		return NULL;
	initStringInfo(&keys);
	initStringInfo(&measures);
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *col = &spec->key[i];
		const SiftAggBin *bin = sift_agg_key_bin(spec, i);
		const char *unit = bin != NULL ? trunc_unit(bin) : NULL;
		const char *name = advice_column(base, col->attno);
		const char *source;

		if (name == NULL || col->derive > 0 || col->jleaf > 0)
			return NULL;
		source = quote_identifier(name);
		if (bin != NULL && bin->date_source)
			source = psprintf("%s::timestamp", source);
		else if (bin != NULL && TupleDescAttr(RelationGetDescr(base), col->attno - 1)->atttypid == TIMESTAMPTZOID)
			source = psprintf("%s AT TIME ZONE 'Etc/UTC'", source);
		if (bin == NULL)
			append_item(&keys, source);
		else if (unit != NULL)
			append_item(&keys, psprintf("date_trunc('%s', %s)", unit, source));
		else
			return NULL;
	}
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *agg = &spec->agg[j];
		const char *column = advice_column(base, agg->arg.attno);
		const char *fn;

		switch (agg->kind)
		{
			case SAGG_COUNT_STAR: fn = "count"; column = "*"; break;
			case SAGG_COUNT: fn = "count"; break;
			case SAGG_SUM: fn = "sum"; break;
			case SAGG_AVG: fn = "avg"; break;
			case SAGG_MIN: fn = "min"; break;
			case SAGG_MAX: fn = "max"; break;
			case SAGG_COUNT_DISTINCT: fn = "count"; break;
			default: return NULL;
		}
		if (column == NULL || agg->arg.derive > 0 || agg->arg.jleaf > 0)
			return NULL;
		append_item(&measures, psprintf("%s(%s%s)", fn,
										agg->kind == SAGG_COUNT_DISTINCT ? "DISTINCT " : "",
										agg->kind == SAGG_COUNT_STAR ? column : quote_identifier(column)));
		if (agg->fclause > 0)
		{
			const char *filter = deparse_quals(base, list_nth(spec->filter, agg->fclause - 1), context, true);

			if (filter == NULL)
				return NULL;
			appendStringInfo(&measures, " FILTER (WHERE %s)", filter);
		}
		if (keys.len == 0 && agg->kind != SAGG_COUNT_STAR)
			append_item(&keys, quote_identifier(column));
	}
	if (spec->fact_quals != NIL)
	{
		const char *predicate = deparse_quals(base, spec->fact_quals, context, false);

		if (predicate == NULL || !sift_derived_predicate_ok(spec->fact_quals, true))
			return NULL;
		where = psprintf(" WHERE %s", predicate);
		if (keys.len == 0)
			foreach_node(Var, v, pull_var_clause((Node *) spec->fact_quals, 0))
			{
				const char *name = get_attname(heapoid, v->varattno, true);

				if (name != NULL)
				{
					append_item(&keys, quote_identifier(name));
					break;
				}
			}
	}
	if (keys.len == 0)
		return NULL;
	options = index ? psprintf(", base = %s", quote_literal_cstr(qualified_relation(RelationGetRelid(base)))) : "";
	return psprintf("CREATE INDEX ON %s USING sift_preagg (%s) WITH (measures = %s%s)%s",
					qualified_relation(heapoid), keys.data, quote_literal_cstr(spec->naggs == 0 ? "count(*)" : measures.data), options, where);
}

static bool
scope_key_type(Oid type, Oid collation)
{
	return sift_scope_word_type(type) || sift_keymap_column_refusal(type, collation) == NULL;
}

static AttrNumber
scope_filter_key(RelOptInfo *dim, AttrNumber member)
{
	foreach_ptr(RestrictInfo, r, dim->baserestrictinfo)
	{
		const OpExpr *op = IsA(r->clause, OpExpr) ? (const OpExpr *) r->clause : NULL;
		const Expr *left, *right, *value;
		const Var *v;

		if (op == NULL || list_length(op->args) != 2)
			continue;
		left = linitial(op->args);
		right = lsecond(op->args);
		v = IsA(left, Var) ? (const Var *) left : IsA(right, Var) ? (const Var *) right : NULL;
		value = (const Expr *) v == left ? right : left;
		if (v != NULL && IsA(value, Const) && !((const Const *) value)->constisnull &&
			v->varno == dim->relid && v->varattno > 0 && v->varattno != member && scope_key_type(v->vartype, v->varcollid) &&
			get_op_opfamily_strategy(op->opno, sift_default_btree_opfamily(v->vartype)) == BTEqualStrategyNumber)
			return v->varattno;
	}
	return InvalidAttrNumber;
}

static AttrNumber
scope_group_key(PlannerInfo *root, RelOptInfo *dim, AttrNumber member)
{
	foreach_node(SortGroupClause, group, root->parse->groupClause)
	{
		const Var *v = sift_agg_plain_var((Node *) get_sortgroupclause_expr(group, root->processed_tlist));

		if (v != NULL && v->varno == dim->relid && v->varattno > 0 && v->varattno != member && scope_key_type(v->vartype, v->varcollid))
			return v->varattno;
	}
	return InvalidAttrNumber;
}

void
sift_agg_scope_index_advice(const AggPlan *p, RelOptInfo *dim, AttrNumber fact, AttrNumber member)
{
	const RangeTblEntry *rte = planner_rt_fetch(dim->relid, p->root);
	const Oid table = planner_rt_fetch(p->rel->relid, p->root)->relid;
	AttrNumber key = scope_filter_key(dim, member);
	const char *fk, *pk, *group, *pairs;
	Oid member_type, member_collation;
	int32 member_typmod;

	if (key <= 0)
		key = scope_group_key(p->root, dim, member);
	if (rte == NULL || rte->rtekind != RTE_RELATION || fact <= 0 || member <= 0 || key <= 0)
		return;
	get_atttypetypmodcoll(rte->relid, member, &member_type, &member_typmod, &member_collation);
	if (!scope_key_type(member_type, member_collation))
		return;
	fk = quote_identifier(get_attname(table, fact, false));
	pk = quote_identifier(get_attname(rte->relid, member, false));
	group = quote_identifier(get_attname(rte->relid, key, false));
	pairs = psprintf("%s(%s, %s)", qualified_relation(rte->relid), pk, group);
	sift_stats_index_advice(table, "scope_join_missing", (int64) p->rel->rows,
		psprintf("CREATE INDEX ON %s USING sift_scope (%s) WITH (pairs = %s)",
				 qualified_relation(table), fk, quote_literal_cstr(pairs)));
}
