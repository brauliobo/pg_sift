#include "postgres.h"

#include "commands/explain.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"

#include "agg/explain.h"

static void
explain_members(const SiftAggSpec *spec, TupleDesc desc, ExplainState *es)
{
	StringInfoData b;

	if (spec->jmembers == NIL)
		return;
	initStringInfo(&b);
	for (int m = 1; m <= list_length(spec->jmembers); m++)
	{
		const SiftAggCol c = sift_agg_member_col(spec, sift_agg_member_vatt(m, false));

		appendStringInfo(&b, "%s%s", m > 1 ? ", " : "", NameStr(TupleDescAttr(desc, c.attno - 1)->attname));
		foreach_node(String, k, sift_agg_member_path(spec, m))
			appendStringInfo(&b, "['%s']", strVal(k));
		appendStringInfo(&b, " %s", format_type_be(c.typid));
	}
	ExplainPropertyText("JSONB Fields Read", b.data, es);
}

void
sift_agg_explain_doc_reads(const SiftAggSpec *spec, TupleDesc desc, ExplainState *es)
{
	const SiftAggExt *ext = spec->ext;

	List	   *expansion = NIL;

	if (ext != NULL && ext->unnest && !ext->row_tests)
	{
		static const char *const names[] = {
			[SAGG_E_UNNEST] = "unnest", [SAGG_E_RECORDSET] = "jsonb_to_recordset",
			[SAGG_E_ELEMS_TEXT] = "jsonb_array_elements_text", [SAGG_E_OBJECT_KEYS] = "jsonb_object_keys",
			[SAGG_E_MEMBERS] = "jsonb_array_elements", [SAGG_E_EACH] = "jsonb_each", [SAGG_E_EACH_TEXT] = "jsonb_each_text"
		};

		expansion = lappend(expansion, psprintf("%s %s", ext->elem.left ? "Left lateral" : "Lateral", names[ext->elem.fn]));
	}
	if (ext != NULL && ext->series.lo > 0)
		expansion = lappend(expansion, ext->series.left ? "Left lateral generate_series" : "Lateral generate_series");
	if (expansion != NIL)
		ExplainPropertyList("Expansion", expansion, es);
	explain_members(spec, desc, es);
	if (ext != NULL && ext->unnest && ext->elem.vread != SAGG_V_NONE)
		ExplainPropertyText("Expanded Value Source", psprintf("%s.*.value", NameStr(TupleDescAttr(desc, ext->elem.attno - 1)->attname)), es);
}

void
sift_agg_explain_parts(const SiftAggSpec *spec, ExplainState *es)
{
	if (spec->nparts == 0)
		return;
	ExplainPropertyInteger("Partitions Considered", NULL, spec->nparts - spec->parts_none, es);
	if (spec->parts_removed + spec->parts_none > 0)
		ExplainPropertyInteger("Partitions Removed", NULL, spec->parts_removed + spec->parts_none, es);
	if (spec->part_finish)
		ExplainPropertyText("Group Finalization", "Per partition", es);
}

void
sift_agg_explain_preagg(const SiftAggSpec *spec, const SiftAggScanStats *stats, ExplainState *es)
{
	const Oid oid = OidIsValid(stats->derived_preagg_oid) ? stats->derived_preagg_oid : spec->derived_preagg;

	if (OidIsValid(oid) && (!es->analyze || stats->derived_preagg_used))
		ExplainPropertyText("Derived Index", get_rel_name(oid), es);
}
