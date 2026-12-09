#include "postgres.h"

#include "catalog/pg_class.h"
#include "catalog/pg_type_d.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"

#include "agg/plan/index_advice.h"
#include "agg/cube.h"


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

		if (name == NULL || col->derive > 0 || col->jleaf > 0)
			return NULL;
		if (bin == NULL)
			append_item(&keys, "%s", quote_identifier(name));
		else if (bin->origin == 0 && bin->status == SDB_OK && bin->stride_us == SIFT_DATEBIN_MONTH)
			append_item(&keys, "date_trunc('month', %s)", quote_identifier(name));
		else if (bin->origin == 0 && bin->status == SDB_OK && bin->stride_us == USECS_PER_DAY)
			append_item(&keys, "date_trunc('day', %s)", quote_identifier(name));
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
					table, keys.data, quote_literal_cstr(measures.data), options);
}
