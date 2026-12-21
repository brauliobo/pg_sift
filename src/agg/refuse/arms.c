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

bool
sift_refuse_noting_arms(void)
{
	return sift_refuse_why_store != NULL || sift_refuse_explaining || sift_refuse_noticing;
}

void
sift_agg_refuse(const char *arm, AggRefusal why, const char *detail, double scan, double normal)
{
	if (sift_refuse_trial_depth > 0 && sift_refuse_noting_arms() && sift_refuse_arms_cx != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(sift_refuse_arms_cx);
		TrialRefusal *tr = palloc(sizeof(TrialRefusal));

		*tr = (TrialRefusal) {arm, detail != NULL ? MemoryContextStrdup(sift_refuse_arms_cx, detail) : NULL, why, scan, normal};
		sift_refuse_trial_refusals = lappend(sift_refuse_trial_refusals, tr);
		MemoryContextSwitchTo(old);
		return;
	}
	sift_refuse_agg_report(arm, why, detail, false, scan, normal);
}

static void
flush_sift_refuse_trial_refusals(void)
{
	List	   *pending = sift_refuse_trial_refusals;

	sift_refuse_trial_refusals = NIL; sift_refuse_trial_depth = 0;
	foreach_ptr(TrialRefusal, tr, pending)
		sift_refuse_agg_report(tr->arm, tr->why, tr->detail, false, tr->scan, tr->normal);
}

int
sift_agg_refuse_enter_level(int level)
{
	int			prev = sift_refuse_cur_query_level;

	sift_refuse_cur_query_level = level > 0 ? level : 1;
	return prev;
}

void
sift_agg_refuse_leave_level(int prev)
{
	sift_refuse_cur_query_level = prev > 0 ? prev : 1;
}

static ArmPrice *
arm_of_candidate(const char *name, Oid candidate_oid)
{
	MemoryContext old;
	ArmPrice   *a;

	foreach_ptr(ArmPrice, x, sift_refuse_arms)
		if (x->level == sift_refuse_cur_query_level && x->candidate_oid == candidate_oid && strcmp(x->name, name) == 0)
			return x;
	sift_xact_touch();
	old = MemoryContextSwitchTo(sift_refuse_arms_cx);
	a = palloc(sizeof(ArmPrice));
	*a = (ArmPrice) {name, get_float8_infinity(), -1, false, AGG_REFUSE_NONE, NULL, 0, NULL, false, false, NULL, 0, 0, sift_refuse_cur_query_level, candidate_oid, InvalidOid, -1, -1.0, -1.0};
	sift_refuse_arms = lappend(sift_refuse_arms, a);
	MemoryContextSwitchTo(old);
	return a;
}

ArmPrice *
arm_of(const char *name)
{
	return arm_of_candidate(name, InvalidOid);
}

static void
apply_candidate(ArmPrice *a, const SiftRefusalCandidate *cand)
{
	if (cand == NULL) return;
	if (OidIsValid(cand->amoid)) a->candidate_am = cand->amoid;
	if (cand->cube_ordinal >= 0) a->cube_ordinal = cand->cube_ordinal;
	if (cand->coverage >= 0.0) a->coverage = cand->coverage;
	if (cand->linked_ratio >= 0.0) a->linked_ratio = cand->linked_ratio;
}

void
sift_agg_arm_candidate_priced(const char *arm, const SiftRefusalCandidate *cand, double scan, double normal)
{
	ArmPrice   *a;

	if (!sift_refuse_noting_arms())
		return;
	a = arm_of_candidate(arm, cand != NULL ? cand->indexoid : InvalidOid);
	apply_candidate(a, cand);
	if (scan < a->scan)
		a->scan = scan;
	if (normal >= 0)
		a->normal = a->normal < 0 ? normal : Min(a->normal, normal);
}

void
sift_agg_arm_candidate_refused(const char *arm, const SiftRefusalCandidate *cand, AggRefusal why, const char *detail, bool of_shape)
{
	ArmPrice   *a;

	if (!sift_refuse_noting_arms())
		return;
	a = arm_of_candidate(arm, cand != NULL ? cand->indexoid : InvalidOid);
	apply_candidate(a, cand);
	if (a->why != AGG_REFUSE_NONE && (of_shape || !a->of_shape))
		return;
	a->why = why;
	a->detail = detail != NULL ? MemoryContextStrdup(sift_refuse_arms_cx, detail) : NULL;
	a->of_shape = of_shape;
}

void
sift_agg_arm_priced_spill(const char *arm, double rows, double scan, double normal, double spill, const char *detail)
{
	ArmPrice   *a;

	if (!sift_refuse_noting_arms())
		return;
	a = arm_of(arm);
	a->scan_rows = Max(a->scan_rows, rows);
	if (scan < a->scan)
	{
		a->scan = scan;
		a->spill = spill;
		a->spill_detail = detail != NULL ? MemoryContextStrdup(sift_refuse_arms_cx, detail) : NULL;
	}
	if (normal >= 0)
		a->normal = a->normal < 0 ? normal : Min(a->normal, normal);
}

void
sift_agg_arm_priced(const char *arm, double scan, double normal)
{
	sift_agg_arm_priced_spill(arm, 0, scan, normal, 0, NULL);
}

void
sift_agg_arm_cost_note(const char *arm, double scan, const char *note)
{
	ArmPrice   *a;

	if (!sift_refuse_noting_arms())
		return;
	a = arm_of(arm);
	if (scan <= a->scan)
		a->cost_note = MemoryContextStrdup(sift_refuse_arms_cx, note);
}

void
sift_agg_arm_used(int level, const char *arm)
{
	if (sift_refuse_noting_arms())
	{
		const int	prev = sift_agg_refuse_enter_level(level);

		arm_of(arm)->used = true;
		sift_agg_refuse_leave_level(prev);
	}
}

/* the first reason stays, but for one about the shape of another form of the statement, or about the scan of a larger table than the one the first names (an unsized one names none) */
static void
arm_refused(const char *arm, AggRefusal why, const char *detail, bool of_shape, double rows)
{
	ArmPrice   *a;

	if (!sift_refuse_noting_arms())
		return;
	a = arm_of(arm);
	if (a->why != AGG_REFUSE_NONE && (of_shape || !a->of_shape) && rows <= a->why_rows)
		return;
	a->why = why;
	a->detail = detail != NULL ? MemoryContextStrdup(sift_refuse_arms_cx, detail) : NULL;
	a->of_shape = of_shape;
	a->why_rows = rows;
}

void
sift_agg_arm_refused_by(const char *arm, AggRefusal why, const char *detail)
{
	arm_refused(arm, why, detail, false, 0);
}

void
sift_agg_arm_refused_rows(const char *arm, AggRefusal why, const char *detail, double rows)
{
	arm_refused(arm, why, detail, false, rows);
}

void
sift_agg_arm_refused_by_shape(const char *arm, AggRefusal why, const char *detail)
{
	arm_refused(arm, why, detail, true, 0);
}

void *
sift_agg_arms_save(void)
{
	List	   *saved = NIL;
	SavedArms  *state;
	MemoryContext old;

	if (!sift_refuse_noting_arms())
		return NULL;
	old = MemoryContextSwitchTo(sift_refuse_arms_cx);
	foreach_ptr(ArmPrice, x, sift_refuse_arms)
	{
		ArmPrice   *c = palloc(sizeof(ArmPrice));
		*c = *x;
		saved = lappend(saved, c);
	}
	state = palloc(sizeof(SavedArms));
	*state = (SavedArms) {saved, sift_refuse_trial_refusals};
	sift_refuse_arms = sift_refuse_trial_refusals = NIL; sift_refuse_trial_depth++;
	MemoryContextSwitchTo(old);
	return state;
}

static AggRefusal arm_why(const ArmPrice *a);

void
sift_agg_arms_restore(void *saved, const char *cost_arm, unsigned propagate_mask, double scan_cost, double normal_cost)
{
	SavedArms  *state = (SavedArms *) saved;
	List	   *trial = sift_refuse_arms;
	ArmPrice   *a;

	if (!sift_refuse_noting_arms())
		return;
	sift_refuse_arms = state != NULL ? state->arms : NIL;
	sift_refuse_trial_refusals = state != NULL ? state->deferred : NIL;
	if (state != NULL && sift_refuse_trial_depth > 0)
		sift_refuse_trial_depth--;
	foreach_ptr(ArmPrice, t, trial)
	{
		const bool scope = strcmp(t->name, "scope") == 0;
		const AggRefusal why = arm_why(t);
		const bool cost = !isinf(t->scan) && why == AGG_REFUSE_COST &&
			(scope ? propagate_mask & 2U : (propagate_mask & 1U) && strcmp(t->name, SIFT_AGG_ARM_SINGLE) == 0);
		const bool shape = cost_arm == NULL && scope && !t->of_shape && why != AGG_REFUSE_NONE;
		ArmPrice   *sa = NULL;

		if (!cost && !shape)
			continue;
		foreach_ptr(ArmPrice, x, sift_refuse_arms)
			if (x->level == t->level && strcmp(x->name, t->name) == 0)
			{ sa = x; break; }
		if (sa == NULL && cost)
		{
			const int prev = sift_agg_refuse_enter_level(t->level);
			sa = arm_of(t->name);
			sift_agg_refuse_leave_level(prev);
			*sa = *t;
		}
		else if (sa != NULL && !sa->used && ((cost && arm_why(sa) != AGG_REFUSE_COST) || (shape && sa->of_shape && isinf(sa->scan) && (propagate_mask & 2U))))
			*sa = *t;
	}
	if (cost_arm == NULL)
		return;
	a = arm_of(cost_arm);
	*a = (ArmPrice) {cost_arm, scan_cost, normal_cost, false, AGG_REFUSE_COST, NULL, 0, NULL, false, false, NULL, a->scan_rows, a->scan_rows, a->level, a->candidate_oid, a->candidate_am, a->cube_ordinal, a->coverage, a->linked_ratio};
}

/* sift.explain_why is planning the statement: the rows of its sift_refuse_arms are kept */
bool
sift_agg_arms_noted(void)
{
	return sift_refuse_noting_arms();
}

/* the arm refused the scan of a larger table than any it priced: its reason is that table's, and the costs it priced are of smaller ones */
static bool
refused_larger(const ArmPrice *a)
{
	return !a->used && a->why_rows > a->scan_rows;
}

static AggRefusal
arm_why(const ArmPrice *a)
{
	if (a->used)
		return AGG_REFUSE_NONE;
	if (isinf(a->scan) || a->placed || refused_larger(a))
		return a->why != AGG_REFUSE_NONE ? a->why : AGG_REFUSE_OTHER;
	return a->spill > 0 && a->normal >= 0 && a->scan - a->spill <= a->normal ? AGG_REFUSE_GROUP_MEMORY : AGG_REFUSE_COST;
}

/*
 * what the row of the arm names beside its reason; EXPLAIN (SIFT) names the costs of a cost refusal and what the scan's was priced from. A scan PostgreSQL dropped although it priced
 * below the normal plan was within its fuzz factor (STD_FUZZ_FACTOR), where the normal plan wins by its order, rows or parallel safety
 */
static const char *
arm_detail(const ArmPrice *a)
{
	const AggRefusal why = arm_why(a);

	if (why == AGG_REFUSE_COST && why != a->why && sift_refuse_explaining && a->normal >= 0)
		return psprintf("sift_cost=%.2f vs pg_cost=%.2f%s%s%s", a->scan, a->normal, a->scan < a->normal && a->scan * PG_COST_FUZZ >= a->normal ? ", equal within PostgreSQL's fuzz factor of 1%" : "",
						a->cost_note != NULL ? ", " : "", a->cost_note != NULL ? a->cost_note : "");
	return why == AGG_REFUSE_GROUP_MEMORY ? a->spill_detail : why == a->why ? a->detail : NULL;
}

void
why_scope_placed(const PlannedStmt *ps)
{
	const char *why = sift_agg_scope_placed(ps);
	ArmPrice   *a;

	if (why == NULL)
		return;
	a = arm_of("scope");
	a->why = AGG_REFUSE_SCOPE;
	a->detail = MemoryContextStrdup(sift_refuse_arms_cx, why);
	a->placed = true;
}

/* the row of the scope arm when no site of the planner priced it: why the statement reads no scope summary, or that it reads one */
void
why_scope_arm(const PlannedStmt *ps)
{
	const char *why;

	foreach_ptr(ArmPrice, a, sift_refuse_arms)
		if (strcmp(a->name, "scope") == 0)
			return;
	if ((why = sift_agg_scope_unread(ps)) != NULL)
		sift_refuse_agg_report("scope", AGG_REFUSE_SCOPE, why, false, 0, -1);
	else if (sift_agg_scope_planned(ps))
		sift_refuse_agg_report("scope", AGG_REFUSE_NONE, NULL, true, 0, -1);
}

/* the rows of the sift_refuse_arms that priced a path for the statement just planned; false: none did */

static bool
arm_match(const Plan *p, Oid arm_id)
{
	return IsA(p, CustomScan) && sift_agg_plan_arm((const CustomScan *) p) == (SiftAggPlanArm) arm_id;
}

static const ArmPrice *
arm_by_name(const List *list, const char *name)
{
	SIFT_LINEAR_WALK(w, list_length(list));
	foreach_ptr(ArmPrice, x, list)
	{
		SIFT_WALK_STEP(w);
		if (strcmp(x->name, name) == 0)
			return x;
	}
	return NULL;
}

bool
sift_refuse_why_arms(const PlannedStmt *ps)
{
	List	   *top = NIL;
	List	   *used_oids = NIL, *used_ams = NIL;
	bool		derived_done = false;

	flush_sift_refuse_trial_refusals();
	SIFT_LINEAR_WALK(arm_w, list_length(sift_refuse_arms));
	foreach_ptr(ArmPrice, a, sift_refuse_arms)
	{
		ListCell   *lc = NULL;

		SIFT_WALK_STEP(arm_w);
		foreach(lc, top)
			if (((ArmPrice *) lfirst(lc))->candidate_oid == a->candidate_oid &&
				strcmp(((ArmPrice *) lfirst(lc))->name, a->name) == 0)
			{
				if (a->level < ((ArmPrice *) lfirst(lc))->level)
					lfirst(lc) = a;
				break;
			}
		if (lc == NULL)
			top = lappend(top, a);
	}
	{
		List	   *winners = NIL;

		SIFT_LINEAR_WALK(top_w, list_length(top));
		foreach_ptr(ArmPrice, a, top)
		{
			SIFT_WALK_STEP(top_w);
			if (ps != NULL)
			{
				if (strcmp(a->name, "scope") == 0)
					a->used = isinf(a->scan) ? sift_agg_scope_planned(ps) : sift_agg_scope_scan_planned(ps);
				else if (OidIsValid(a->candidate_oid) || strncmp(a->name, "sift_", 5) == 0)
				{
					if (!derived_done)
					{
						sift_agg_stmt_collect_derived(ps, &used_oids, &used_ams);
						derived_done = true;
					}
					a->used = OidIsValid(a->candidate_oid) ? list_member_oid(used_oids, a->candidate_oid)
						: list_member_oid(used_ams, get_index_am_oid(a->name, true));
					if (a->used && OidIsValid(a->candidate_oid) && arm_by_name(winners, a->name) == NULL)
						winners = lappend(winners, a);
				}
				else
				{
					const SiftAggPlanArm arm = sift_agg_plan_arm_from_name(a->name);

					if (arm != SIFT_AGG_PLAN_ARM_NONE)
						a->used = a->level == 1 ? sift_agg_plan_top_arm_used(ps->planTree, arm) :
							plan_has(ps->planTree, ps->subplans, arm_match, (Oid) arm);
				}
			}
		}
		SIFT_LINEAR_WALK(rep_w, list_length(top));
		foreach_ptr(ArmPrice, a, top)
		{
			const bool	priced = !isinf(a->scan) && !refused_larger(a);
			const ArmPrice *w = (!a->used && OidIsValid(a->candidate_oid)) ? arm_by_name(winners, a->name) : NULL;

			SIFT_WALK_STEP(rep_w);
			sift_refuse_agg_report_arm(a->name, arm_why(a), arm_detail(a), a->used, priced ? a->scan : 0, priced ? a->normal : -1, a, w);
		}
		list_free(winners);
	}
	list_free(used_oids);
	list_free(used_ams);
	return top != NIL;
}

