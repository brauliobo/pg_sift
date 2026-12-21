/*
 * agg/refuse/ - sift.explain_refusals and sift.explain_why: why a query kept the normal plan.
 *
 * sift.explain_why plans a SELECT without running it and reports, as the rows of the registry (refuse.h), whether the plan reads a sift_col index and, if not, why. With
 * sift.explain_refusals on the reasons are reported as a notice, and with sift.count_refusals they are counted in sift.stats(); EXPLAIN (SIFT) keeps them for the report of its plan.
 */
#include "postgres.h"

#include <math.h>

#include "access/tupdesc.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "fmgr.h"
#include "funcapi.h"
#include "nodes/extensible.h"
#include "nodes/parsenodes.h"
#include "optimizer/optimizer.h"
#include "commands/defrem.h"
#include "commands/prepare.h"
#include "nodes/nodeFuncs.h"
#include "parser/parse_coerce.h"
#include "parser/parse_collate.h"
#include "parser/parse_expr.h"
#include "parser/parse_node.h"
#include "utils/plancache.h"
#include "tcop/tcopprot.h"
#include "utils/lsyscache.h"
#include "utils/builtins.h"
#include "utils/float.h"
#include "utils/guc.h"
#include "utils/memutils.h"
#include "utils/tuplestore.h"

#include "agg/plan_id.h"
#include "agg/refuse.h"
#include "agg/scope/scope.h"
#include "agg/stats.h"
#include "core/dispatch.h"
#include "core/limits.h"
#include "core/sift.h"
#include "core/steps.h"
#include "core/sql/api.h"


#include "agg/refuse/int.h"

#define AGG_REFUSAL_ROW(id, slug, text, limit, by_design, action) {slug, text, limit, by_design, action},
static const struct
{
	const char *slug;
	const char *text;
	bool		limit;
	bool		by_design;
	const char *action;
}			refusals[] = {{NULL, NULL, false, false, NULL}, SIFT_AGG_REFUSALS(AGG_REFUSAL_ROW)};

/* the ids of core/limits.h: the name sift.stats counts a refusal by a limit under */
static const char *const limit_names[] = {
#define LIMIT_NAME(id, macro, file, value, unit, what, behaviour, setting, hooked) #id,
	SIFT_LIMITS(LIMIT_NAME)
#undef LIMIT_NAME
};

static const char *
candidate_label(const char *arm)
{
	static const struct
	{
		const char *id;
		const char *label;
	} candidates[] = {
		{SIFT_AGG_ARM_SINGLE, "Aggregate"}, {SIFT_AGG_ARM_TWO_LEVEL, "Two-Level Aggregate"}, {"scope", "Scope"},
		{SIFT_AGG_ARM_TOPN, "Top-N"}, {"window", "Window"}, {"search", "Search"}, {"index", "Index scan"},
		{"sift_proj", "Projection"}, {"sift_preagg", "Preaggregate"}, {"sift_scope", "Scope index"}
	};

	for (int i = 0; i < lengthof(candidates); i++)
		if (strcmp(arm, candidates[i].id) == 0)
			return candidates[i].label;
	return arm;
}

static const Oid why_types_51[] = {TEXTOID, BOOLOID, TEXTOID, TEXTOID, FLOAT8OID, FLOAT8OID};
static const Oid why_types_60[] = {TEXTOID, BOOLOID, TEXTOID, TEXTOID, TEXTOID, FLOAT8OID, FLOAT8OID};
static const Oid why_types[] = {TEXTOID, BOOLOID, TEXTOID, TEXTOID, TEXTOID, FLOAT8OID, FLOAT8OID, TEXTOID};

static const WhyLayout why_layouts[] = {
	{lengthof(why_types_51), why_types_51, 4, -1},
	{lengthof(why_types_60), why_types_60, 5, -1},
	{lengthof(why_types), why_types, 5, 7},
};

const WhyLayout *
sift_refuse_why_layout_for(int natts)
{
	switch (natts)
	{
		case lengthof(why_types_51):
			return &why_layouts[0];
		case lengthof(why_types_60):
			return &why_layouts[1];
		default:
			return &why_layouts[lengthof(why_layouts) - 1];
	}
}

static void
explain_note(const char *arm, const char *slug, const char *reason, const ArmPrice *a, double scan, double normal)
{
	MemoryContext old = MemoryContextSwitchTo(sift_refuse_explain_cx);
	SiftRefusalNote *n = palloc0(sizeof(SiftRefusalNote));
	const Oid	coid = a != NULL ? a->candidate_oid : InvalidOid;
	const Oid	cam = a != NULL ? a->candidate_am : InvalidOid;

	*n = (SiftRefusalNote) {
		.arm = pstrdup(arm),
		.slug = slug,
		.reason = pstrdup(reason),
		.candidate = pstrdup(candidate_label(arm)),
		.candidate_oid = coid,
		.cube_ordinal = a != NULL ? a->cube_ordinal : -1,
		.scan_cost = scan,
		.normal_cost = normal,
		.coverage = a != NULL ? a->coverage : -1.0,
		.linked_ratio = a != NULL ? a->linked_ratio : -1.0
	};
	if (OidIsValid(coid))
	{
		char *rname = get_rel_name(coid);
		if (rname != NULL) n->candidate_name = pstrdup(rname);
	}
	if (OidIsValid(cam))
	{
		char *amname = get_am_name(cam);
		if (amname != NULL) n->candidate_am = pstrdup(amname);
	}
	sift_refuse_explained = lappend(sift_refuse_explained, n);
	MemoryContextSwitchTo(old);
}

static void
emit_arm(const char *name, AggRefusal why, const char *detail, bool used, double scan, double normal, const ArmPrice *a, const ArmPrice *winner)
{
	const bool	has_why = why > AGG_REFUSE_NONE && why < AGG_REFUSE_COUNT;
	const char *slug = has_why ? refusals[why].slug : NULL;
	const char *action = has_why ? refusals[why].action : NULL;
	const char *base_text = has_why ? refusals[why].text : NULL;
	const char *reason;

	if (why == AGG_REFUSE_COST && a != NULL && why != a->why)
	{
		const bool	want_detail = sift_refuse_explaining || sift_refuse_why_store != NULL;

		if (winner != NULL && OidIsValid(a->candidate_oid))
		{
			char *wname = get_rel_name(winner->candidate_oid);
			base_text = "another summary candidate was selected";
			detail = want_detail ? psprintf("winner=%s, scan_cost=%.2f vs winner_cost=%.2f, normal_cost=%.2f",
											wname ? wname : "summary", a->scan, winner->scan, a->normal) : NULL;
		}
		else if (a->normal >= 0 && a->scan * PG_COST_FUZZ < a->normal)
		{
			base_text = "another plan was chosen";
			detail = !OidIsValid(a->candidate_oid) ? detail : want_detail ? psprintf("scan_cost=%.2f vs base_cost=%.2f", a->scan, a->normal) : NULL;
		}
	}
	reason = !has_why ? NULL : detail ? psprintf("%s (%s)", base_text, detail) : base_text;

	if (sift_refuse_why_store != NULL)
	{
		const WhyLayout *layout = sift_refuse_why_layout_for(sift_refuse_why_desc->natts);
		Datum		v[lengthof(why_types)] = {0};
		bool		n[lengthof(why_types)] = {false, false, used || slug == NULL, used || reason == NULL, used || action == NULL};

		v[0] = CStringGetTextDatum(name);
		v[1] = BoolGetDatum(used);
		v[2] = n[2] ? (Datum) 0 : CStringGetTextDatum(slug);
		v[3] = n[3] ? (Datum) 0 : CStringGetTextDatum(reason);
		v[4] = n[4] ? (Datum) 0 : CStringGetTextDatum(action);
		v[layout->cost_col] = Float8GetDatum(scan);
		v[layout->cost_col + 1] = Float8GetDatum(normal);
		n[layout->cost_col] = scan == 0;
		n[layout->cost_col + 1] = scan == 0 || normal < 0;
		if (layout->index_col >= 0)
		{
			char	   *rname = NULL;

			if (a != NULL && OidIsValid(a->candidate_oid))
				rname = get_rel_name(a->candidate_oid);
			if (rname != NULL)
			{
				v[layout->index_col] = CStringGetTextDatum(rname);
				n[layout->index_col] = false;
			}
			else
				n[layout->index_col] = true;
		}
		tuplestore_putvalues(sift_refuse_why_store, sift_refuse_why_desc, v, n);
	}
	else if (!used && slug != NULL && reason != NULL && sift_refuse_explaining)
		explain_note(name, slug, reason, a, scan, normal);
	else if (!used && slug != NULL && reason != NULL && sift_refuse_notice)
		ereport(NOTICE, (errmsg("Sift aggregate candidate declined [%s] — %s", slug, reason), errdetail("arm: %s", name), errhint("%s", action ? action : "")));
}

/* a decision about the plan of the statement as a whole */
void
sift_refuse_agg_report_arm(const char *name, AggRefusal why, const char *detail, bool used, double scan, double normal, const ArmPrice *a, const ArmPrice *winner)
{
	if (!sift_explain_refusals)
		return;
	if (!used && why != AGG_REFUSE_NONE)
		sift_stats_refusal(why, -1);
	emit_arm(name, why, detail, used, scan, normal, a, winner);
}

void
sift_refuse_agg_report(const char *name, AggRefusal why, const char *detail, bool used, double scan, double normal) { sift_refuse_agg_report_arm(name, why, detail, used, scan, normal, NULL, NULL); }

/* the sift_refuse_arms of the statement being planned are kept: for sift.explain_why, or for the report of EXPLAIN (SIFT) */

bool
sift_agg_refusal_row(int i, const char **slug, const char **text, const char **action, bool *limit)
{
	if (i < 1 || i >= AGG_REFUSE_COUNT)
		return false;
	*slug = refusals[i].slug;
	*text = refusals[i].text;
	*action = refusals[i].action;
	*limit = refusals[i].limit;
	return true;
}

const char *sift_agg_limit_name(int lim) { return limit_names[lim]; }
