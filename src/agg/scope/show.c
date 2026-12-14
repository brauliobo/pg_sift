/*
 * agg/scope/show.c - the EXPLAIN lines every node of the scope aggregate prints, whatever format reads it (docs/SCOPES.md): the relation and the scope it reads (Scope Index), the keys (Scope
 * Keys: their number when the statement names them by constants, else the expression the node evaluates when it starts, and in a run the number it had; all: every key of the summary;
 * Scope Keys From: the relations the statement joins to the key narrow them),
 * whether a fact counts once or once for each pair of its member (Scope Semantics), the scope whose key the statement groups by (Scope Group Key), and in a run why the node ran the join
 * instead (Scope Fallback).
 */
#include "postgres.h"

#include "access/genam.h"
#include "commands/explain.h"
#include "utils/array.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/ruleutils.h"

#include "agg/explain.h"
#include "agg/scope/scope.h"
#include "core/explain.h"

const char *
sift_agg_scope_repair_reason(bool distinct, bool minmax, bool updated)
{
	if (distinct)
		return "distinct values cannot be repaired";
	if (minmax)
		return updated ? "minimum or maximum cannot be repaired after column updates" :
			"minimum or maximum cannot be repaired after pair edits";
	return "aggregate values cannot be represented exactly";
}

static const char *
scope_name(Relation rel, int ord)
{
	const SiftScopeSpecs *specs = sift_scope_specs(rel);

	return specs != NULL && ord < specs->n ? specs->s[ord]->key_name : "?";
}

int
sift_agg_scope_const_keys(const Const *c)
{
	ArrayType  *a;
	Datum	   *vals;
	bool	   *nulls;
	int			n,
				u = 0;
	int16		typlen;
	bool		typbyval;
	char		typalign;
	const Oid	elem = get_element_type(c->consttype);

	if (c->constisnull)
		return 0;
	if (!OidIsValid(elem))
		return 1;
	a = DatumGetArrayTypeP(c->constvalue);
	get_typlenbyvalalign(elem, &typlen, &typbyval, &typalign);
	deconstruct_array(a, elem, typlen, typbyval, typalign, &vals, &nulls, &n);
	for (int i = 0; i < n; i++)
	{
		bool		seen = nulls[i];

		for (int j = 0; j < i && !seen; j++)
			seen = !nulls[j] && datumIsEqual(vals[i], vals[j], typbyval, typlen);
		u += !seen;
	}
	return u;
}

static void
show_keys(const ScopeShow *s, PlanState *ps, List *ancestors, ExplainState *es)
{
	char	   *expr;

	if (s->spec->key_rel)
		ExplainPropertyText("Scope Keys From", "Joined relations", es);
	if (s->key == NULL)
	{
		if (!s->spec->key_rel)
			ExplainPropertyText("Scope Key", "All", es);
		else if (s->nkeys >= 0)
			ExplainPropertyInteger("Scope Key Count", NULL, s->nkeys, es);
		return;
	}
	if (IsA(s->key, Const))
	{
		ExplainPropertyInteger("Scope Key Count", NULL, sift_agg_scope_const_keys((const Const *) s->key), es);
		return;
	}
	expr = deparse_expression((Node *) s->key, set_deparse_context_plan(es->deparse_cxt, ps->plan, ancestors), es->verbose, false);
	ExplainPropertyText("Scope Key", expr, es);
	if (s->nkeys >= 0)
		ExplainPropertyInteger("Scope Key Count", NULL, s->nkeys, es);
}

void
sift_agg_scope_show(const ScopeShow *s, PlanState *ps, List *ancestors, ExplainState *es)
{
	Relation    summary = OidIsValid(s->spec->summary_oid) ? index_open(s->spec->summary_oid, AccessShareLock) : s->rel;
	const char *name = scope_name(summary, s->spec->ord);

	ExplainPropertyText("Scope Index", psprintf("%s (%s)", RelationGetRelationName(summary), name), es);
	show_keys(s, ps, ancestors, es);
	ExplainPropertyText("Scope Row Matching", s->spec->once ? "Once per member" : "Once per matching key and member", es);
	if (s->spec->by_key || s->spec->grouped_const)
		ExplainPropertyText("Scope Group Key", name, es);
	if (summary != s->rel)
		index_close(summary, NoLock);
	if (s->fallback != NULL)
		ExplainPropertyText("Scope Fallback", s->fallback, es);
}

void
sift_agg_scope_show_scan(const SiftAggScanStats *stats, int workers, const char *serial_because, bool unnest, ExplainState *es)
{
	if (workers > 0)
		ExplainPropertyInteger("Workers Launched", NULL, workers, es);
	ExplainPropertyUInteger("Rows Checked Against Heap", NULL, stats->heap_vet_rows, es);
	if (stats->heap_vet_rows > 0 && sift_explain_wanted(es))
		sift_agg_explain_heap_checks(es, stats->heap_vet_blocks, stats->heap_rows_dead, stats->heap_vet_why);
	if (unnest || stats->heap_reread_rows > 0)
		ExplainPropertyUInteger("Rows Reread From Heap", NULL, stats->heap_reread_rows, es);
	if (!sift_explain_wanted(es))
		return;
	ExplainPropertyUInteger("Granules Scanned", NULL, stats->grans, es);
	ExplainPropertyUInteger("Granules Pruned By Zone Map", NULL, stats->grans_pruned_zone, es);
	ExplainPropertyUInteger("Granules Pruned By Skip Index", NULL, stats->grans_pruned_skip, es);
	if (serial_because != NULL)
		ExplainPropertyText("Serial Because", serial_because, es);
}
