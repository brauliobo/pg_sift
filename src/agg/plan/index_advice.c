#include "postgres.h"

#include "catalog/pg_class.h"
#include "catalog/pg_type_d.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "access/stratnum.h"

#include "agg/plan/index_advice.h"
#include "agg/cube.h"
#include "agg/plan/int.h"
#include "agg/stats.h"
#include "core/compat.h"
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
append_item(StringInfo out, const char *fmt, const char *name)
{
	if (out->len != 0)
		appendStringInfoString(out, ", ");
	appendStringInfo(out, fmt, name);
}

char *
sift_agg_index_advice(Relation base, const SiftAggSpec *spec)
{
	const bool index = base->rd_rel->relkind == RELKIND_INDEX;
	const Oid   heapoid = index ? base->rd_index->indrelid : RelationGetRelid(base);
	StringInfoData keys;
	StringInfoData measures;
	char       *options;
	char       *table;

	if (spec->nkeys == 0 || spec->ext != NULL || spec->nfilters != 0)
		return NULL;
	initStringInfo(&keys);
	initStringInfo(&measures);
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *col = &spec->key[i];
		const SiftAggBin *bin = sift_agg_key_bin(spec, i);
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
			append_item(&keys, "%s", source);
		else if (bin->origin == 0 && bin->status == SDB_OK && bin->stride_us == SIFT_DATEBIN_MONTH)
			append_item(&keys, "date_trunc('month', %s)", source);
		else if (bin->origin == 0 && bin->status == SDB_OK && bin->stride_us == USECS_PER_DAY)
			append_item(&keys, "date_trunc('day', %s)", source);
		else
			return NULL;
	}
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *agg = &spec->agg[j];
		const char *column = advice_column(base, agg->arg.attno);
		const char *fmt;

		switch (agg->kind)
		{
			case SAGG_COUNT_STAR: fmt = "count(%s)"; column = "*"; break;
			case SAGG_COUNT: fmt = "count(%s)"; break;
			case SAGG_SUM: fmt = "sum(%s)"; break;
			case SAGG_AVG: fmt = "avg(%s)"; break;
			case SAGG_MIN: fmt = "min(%s)"; break;
			case SAGG_MAX: fmt = "max(%s)"; break;
			case SAGG_COUNT_DISTINCT: fmt = "count(DISTINCT %s)"; break;
			default: return NULL;
		}
		if (column == NULL || agg->arg.derive > 0 || agg->arg.jleaf > 0)
			return NULL;
		append_item(&measures, fmt, agg->kind == SAGG_COUNT_STAR ? column : quote_identifier(column));
	}
	table = quote_qualified_identifier(get_namespace_name(get_rel_namespace(heapoid)), get_rel_name(heapoid));
	options = index ? psprintf(", base = %s", quote_literal_cstr(RelationGetRelationName(base))) : "";
	return psprintf("CREATE INDEX ON %s USING sift_preagg (%s) WITH (measures = %s%s)",
					table, keys.data, quote_literal_cstr(spec->naggs == 0 ? "count(*)" : measures.data), options);
}

static char *
qualified_relation(Oid oid)
{
	return quote_qualified_identifier(get_namespace_name(get_rel_namespace(oid)), get_rel_name(oid));
}

static bool
integer_type(Oid type)
{
	return type == INT2OID || type == INT4OID || type == INT8OID;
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
			v->varno == dim->relid && v->varattno > 0 && v->varattno != member && integer_type(v->vartype) &&
			get_op_opfamily_strategy(op->opno, sift_default_btree_opfamily(v->vartype)) == BTEqualStrategyNumber)
			return v->varattno;
	}
	return InvalidAttrNumber;
}

void
sift_agg_scope_index_advice(const AggPlan *p, RelOptInfo *dim, AttrNumber fact, AttrNumber member)
{
	const RangeTblEntry *rte = planner_rt_fetch(dim->relid, p->root);
	const Oid table = planner_rt_fetch(p->rel->relid, p->root)->relid;
	const AttrNumber key = scope_filter_key(dim, member);
	const char *fk, *pk, *group, *pairs;

	if (rte == NULL || rte->rtekind != RTE_RELATION || fact <= 0 || member <= 0 || key <= 0 ||
		!integer_type(get_atttype(rte->relid, member)))
		return;
	fk = quote_identifier(get_attname(table, fact, false));
	pk = quote_identifier(get_attname(rte->relid, member, false));
	group = quote_identifier(get_attname(rte->relid, key, false));
	pairs = psprintf("%s(%s, %s)", qualified_relation(rte->relid), pk, group);
	sift_stats_index_advice(table, "scope_join_missing", (int64) p->rel->rows,
		psprintf("CREATE INDEX ON %s USING sift_scope (%s) WITH (pairs = %s)",
				 qualified_relation(table), fk, quote_literal_cstr(pairs)));
}
