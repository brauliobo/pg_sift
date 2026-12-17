/*
 * agg/refuse.c - sift.explain_refusals and sift.explain_why: why a query kept the normal plan.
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

PG_FUNCTION_INFO_V1(sift_agg_explain_why);

bool		sift_explain_refusals = false;
static bool notice_refusals = false;
static bool count_refusals = false;
static bool explaining = false;			/* EXPLAIN (SIFT): the statement being explained is planned, its refusals are kept for the plan's report */
static List *explained;
static List *executed_preagg_oids;		/* stored preagg OIDs executed during EXPLAIN (ANALYZE, SIFT), reconciled in agg_explain_take() */
static MemoryContext explain_cx;			/* the context of the EXPLAIN statement: it holds explained until the plan is printed */
static Tuplestorestate *why_store;
static TupleDesc why_desc;
static bool noticing = false;			/* sift.explain_refusals or sift.count_refusals: the arms of the statement being planned are reported when its planning ends */
static MemoryContext arms_cx;				/* the context that holds the arms of the statement being planned: of the EXPLAIN or sift.explain_why call, or of the planning */
static MemoryContext watched_cx;			/* the last context forget_cx is registered on */

/* an arm of the aggregate that priced a path for the statement sift.explain_why plans: the cheapest of its paths, of the normal plan beside it, and whether the plan takes it */
typedef struct ArmPrice
{
	const char *name;
	double		scan;
	double		normal;
	bool		used;
	AggRefusal	why;
	const char *detail;			/* what the arm refused: an expression of the statement, a capability; NULL: none named */
	double		spill;			/* of the cheapest scan, the cost of the spill of its groups (sift_agg_arm_priced_spill) */
	const char *spill_detail;
	bool		of_shape;		/* why is about the shape of one form of the statement: the reason a planning of another form names replaces it */
	bool		placed;			/* why is the plan's (why_scope_placed): whatever the arm priced, it is the reason */
	const char *cost_note;		/* what the cheapest scan was priced from (sift_agg_arm_cost_note), for EXPLAIN (SIFT) */
	double		why_rows;		/* the rows of the table whose scan why refused (0: not named) */
	double		scan_rows;		/* the most rows of a table whose scan the arm priced (0: not named) */
	int			level;			/* PlannerInfo.query_level of the query that recorded this arm */
	Oid			candidate_oid;	/* InvalidOid for generic arms; candidate index OID for competing derived/preagg arms */
	Oid			candidate_am;	/* access method OID of candidate_oid */
	int			cube_ordinal;	/* matched cube ordinal (-1 if unset) */
	double		coverage;		/* estimated effective coverage fraction in [0, 1] (< 0 if unset) */
	double		linked_ratio;	/* linked_rows / rows ratio in [0, 1] (< 0 if unset) */
} ArmPrice;

static List *arms;
static List *trial_refusals;
static int	trial_depth = 0;
static int	cur_query_level = 1;

typedef struct TrialRefusal
{
	const char *arm, *detail;
	AggRefusal	why;
	double		scan, normal;
} TrialRefusal;

typedef struct SavedArms { List *arms, *deferred; } SavedArms;

/* PostgreSQL's fuzz factor of path costs (STD_FUZZ_FACTOR, optimizer/util/pathnode.c): add_path takes paths this close as costing the same */
#define PG_COST_FUZZ	1.01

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
		{SIFT_AGG_ARM_SINGLE, "Aggregate"}, {"scope", "Scope"}, {SIFT_AGG_ARM_TOPN, "Top-N"},
		{"window", "Window"}, {"search", "Search"}, {"index", "Index scan"},
		{"sift_proj", "Projection"}, {"sift_preagg", "Preaggregate"}, {"sift_scope", "Scope index"}
	};

	for (int i = 0; i < lengthof(candidates); i++)
		if (strcmp(arm, candidates[i].id) == 0)
			return candidates[i].label;
	return arm;
}

#define WHY_NCOLS 7
static const Oid why_types[WHY_NCOLS] = {TEXTOID, BOOLOID, TEXTOID, TEXTOID, TEXTOID, FLOAT8OID, FLOAT8OID};
static const Oid why_types_51[WHY_NCOLS - 1] = {TEXTOID, BOOLOID, TEXTOID, TEXTOID, FLOAT8OID, FLOAT8OID};

static void
explain_note(const char *arm, const char *slug, const char *reason, const ArmPrice *a, double scan, double normal)
{
	MemoryContext old = MemoryContextSwitchTo(explain_cx);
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
	explained = lappend(explained, n);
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
		if (winner != NULL && OidIsValid(a->candidate_oid))
		{
			char *wname = get_rel_name(winner->candidate_oid);
			base_text = "another summary candidate was selected";
			detail = explaining ? psprintf("winner=%s, scan_cost=%.2f vs winner_cost=%.2f, normal_cost=%.2f",
										   wname ? wname : "summary", a->scan, winner->scan, a->normal) : NULL;
		}
		else if (a->normal >= 0 && a->scan * PG_COST_FUZZ < a->normal)
		{
			base_text = "another plan was chosen";
			detail = !OidIsValid(a->candidate_oid) ? detail : explaining ? psprintf("scan_cost=%.2f vs base_cost=%.2f", a->scan, a->normal) : NULL;
		}
	}
	reason = !has_why ? NULL : detail ? psprintf("%s (%s)", base_text, detail) : base_text;

	if (why_store != NULL)
	{
		Datum		v[WHY_NCOLS];
		bool		n[WHY_NCOLS] = {false, false, used || slug == NULL, used || reason == NULL, used || action == NULL};
		int			cost = why_desc->natts - 2;

		v[0] = CStringGetTextDatum(name);
		v[1] = BoolGetDatum(used);
		v[2] = n[2] ? (Datum) 0 : CStringGetTextDatum(slug);
		v[3] = n[3] ? (Datum) 0 : CStringGetTextDatum(reason);
		v[4] = n[4] ? (Datum) 0 : CStringGetTextDatum(action);
		v[cost] = Float8GetDatum(scan);
		v[cost + 1] = Float8GetDatum(normal);
		n[cost] = scan == 0;
		n[cost + 1] = scan == 0 || normal < 0;
		tuplestore_putvalues(why_store, why_desc, v, n);
	}
	else if (!used && slug != NULL && reason != NULL && explaining)
		explain_note(name, slug, reason, a, scan, normal);
	else if (!used && slug != NULL && reason != NULL && notice_refusals)
		ereport(NOTICE, (errmsg("Sift aggregate candidate declined [%s] — %s", slug, reason), errdetail("arm: %s", name), errhint("%s", action ? action : "")));
}

/* a decision about the plan of the statement as a whole */
static void
agg_report_arm(const char *name, AggRefusal why, const char *detail, bool used, double scan, double normal, const ArmPrice *a, const ArmPrice *winner)
{
	if (!sift_explain_refusals)
		return;
	if (!used && why != AGG_REFUSE_NONE)
		sift_stats_refusal(why, -1);
	emit_arm(name, why, detail, used, scan, normal, a, winner);
}

static void
agg_report(const char *name, AggRefusal why, const char *detail, bool used, double scan, double normal) { agg_report_arm(name, why, detail, used, scan, normal, NULL, NULL); }

/* the arms of the statement being planned are kept: for sift.explain_why, or for the report of EXPLAIN (SIFT) */
static bool
noting_arms(void)
{
	return why_store != NULL || explaining || noticing;
}

void
sift_agg_refuse(const char *arm, AggRefusal why, const char *detail, double scan, double normal)
{
	if (trial_depth > 0 && noting_arms() && arms_cx != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(arms_cx);
		TrialRefusal *tr = palloc(sizeof(TrialRefusal));

		*tr = (TrialRefusal) {arm, detail != NULL ? MemoryContextStrdup(arms_cx, detail) : NULL, why, scan, normal};
		trial_refusals = lappend(trial_refusals, tr);
		MemoryContextSwitchTo(old);
		return;
	}
	agg_report(arm, why, detail, false, scan, normal);
}

static void
flush_trial_refusals(void)
{
	List	   *pending = trial_refusals;

	trial_refusals = NIL; trial_depth = 0;
	foreach_ptr(TrialRefusal, tr, pending)
		agg_report(tr->arm, tr->why, tr->detail, false, tr->scan, tr->normal);
}

int
sift_agg_refuse_enter_level(int level)
{
	int			prev = cur_query_level;

	cur_query_level = level > 0 ? level : 1;
	return prev;
}

void
sift_agg_refuse_leave_level(int prev)
{
	cur_query_level = prev > 0 ? prev : 1;
}

static ArmPrice *
arm_of_candidate(const char *name, Oid candidate_oid)
{
	MemoryContext old;
	ArmPrice   *a;

	foreach_ptr(ArmPrice, x, arms)
		if (x->level == cur_query_level && x->candidate_oid == candidate_oid && strcmp(x->name, name) == 0)
			return x;
	sift_xact_touch();
	old = MemoryContextSwitchTo(arms_cx);
	a = palloc(sizeof(ArmPrice));
	*a = (ArmPrice) {name, get_float8_infinity(), -1, false, AGG_REFUSE_NONE, NULL, 0, NULL, false, false, NULL, 0, 0, cur_query_level, candidate_oid, InvalidOid, -1, -1.0, -1.0};
	arms = lappend(arms, a);
	MemoryContextSwitchTo(old);
	return a;
}

static ArmPrice *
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

	if (!noting_arms())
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

	if (!noting_arms())
		return;
	a = arm_of_candidate(arm, cand != NULL ? cand->indexoid : InvalidOid);
	apply_candidate(a, cand);
	if (a->why != AGG_REFUSE_NONE && (of_shape || !a->of_shape))
		return;
	a->why = why;
	a->detail = detail != NULL ? MemoryContextStrdup(arms_cx, detail) : NULL;
	a->of_shape = of_shape;
}

void
sift_agg_arm_priced_spill(const char *arm, double rows, double scan, double normal, double spill, const char *detail)
{
	ArmPrice   *a;

	if (!noting_arms())
		return;
	a = arm_of(arm);
	a->scan_rows = Max(a->scan_rows, rows);
	if (scan < a->scan)
	{
		a->scan = scan;
		a->spill = spill;
		a->spill_detail = detail != NULL ? MemoryContextStrdup(arms_cx, detail) : NULL;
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

	if (!noting_arms())
		return;
	a = arm_of(arm);
	if (scan <= a->scan)
		a->cost_note = MemoryContextStrdup(arms_cx, note);
}

void
sift_agg_arm_used(int level, const char *arm)
{
	if (noting_arms())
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

	if (!noting_arms())
		return;
	a = arm_of(arm);
	if (a->why != AGG_REFUSE_NONE && (of_shape || !a->of_shape) && rows <= a->why_rows)
		return;
	a->why = why;
	a->detail = detail != NULL ? MemoryContextStrdup(arms_cx, detail) : NULL;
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

	if (!noting_arms())
		return NULL;
	old = MemoryContextSwitchTo(arms_cx);
	foreach_ptr(ArmPrice, x, arms)
	{
		ArmPrice   *c = palloc(sizeof(ArmPrice));
		*c = *x;
		saved = lappend(saved, c);
	}
	state = palloc(sizeof(SavedArms));
	*state = (SavedArms) {saved, trial_refusals};
	arms = trial_refusals = NIL; trial_depth++;
	MemoryContextSwitchTo(old);
	return state;
}

static AggRefusal arm_why(const ArmPrice *a);

void
sift_agg_arms_restore(void *saved, const char *cost_arm, unsigned propagate_mask, double scan_cost, double normal_cost)
{
	SavedArms  *state = (SavedArms *) saved;
	List	   *trial = arms;
	ArmPrice   *a;

	if (!noting_arms())
		return;
	arms = state != NULL ? state->arms : NIL;
	trial_refusals = state != NULL ? state->deferred : NIL;
	if (state != NULL && trial_depth > 0)
		trial_depth--;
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
		foreach_ptr(ArmPrice, x, arms)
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

/* sift.explain_why is planning the statement: the rows of its arms are kept */
bool
sift_agg_arms_noted(void)
{
	return noting_arms();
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

	if (why == AGG_REFUSE_COST && why != a->why && explaining && a->normal >= 0)
		return psprintf("sift_cost=%.2f vs pg_cost=%.2f%s%s%s", a->scan, a->normal, a->scan < a->normal && a->scan * PG_COST_FUZZ >= a->normal ? ", equal within PostgreSQL's fuzz factor of 1%" : "",
						a->cost_note != NULL ? ", " : "", a->cost_note != NULL ? a->cost_note : "");
	return why == AGG_REFUSE_GROUP_MEMORY ? a->spill_detail : why == a->why ? a->detail : NULL;
}

static void
why_scope_placed(const PlannedStmt *ps)
{
	const char *why = sift_agg_scope_placed(ps);
	ArmPrice   *a;

	if (why == NULL)
		return;
	a = arm_of("scope");
	a->why = AGG_REFUSE_SCOPE;
	a->detail = MemoryContextStrdup(arms_cx, why);
	a->placed = true;
}

/* the row of the scope arm when no site of the planner priced it: why the statement reads no scope summary, or that it reads one */
static void
why_scope_arm(const PlannedStmt *ps)
{
	const char *why;

	foreach_ptr(ArmPrice, a, arms)
		if (strcmp(a->name, "scope") == 0)
			return;
	if ((why = sift_agg_scope_unread(ps)) != NULL)
		agg_report("scope", AGG_REFUSE_SCOPE, why, false, 0, -1);
	else if (sift_agg_scope_planned(ps))
		agg_report("scope", AGG_REFUSE_NONE, NULL, true, 0, -1);
}

/* the rows of the arms that priced a path for the statement just planned; false: none did */
static bool plan_has(const Plan *p, const List *subplans, bool (*test) (const Plan *, Oid), Oid amoid);

static bool
arm_match(const Plan *p, Oid arm_id)
{
	return IsA(p, CustomScan) && sift_agg_plan_arm((const CustomScan *) p) == (SiftAggPlanArm) arm_id;
}

static bool
why_arms(const PlannedStmt *ps)
{
	List	   *top = NIL;
	List	   *used_oids = NIL, *used_ams = NIL;
	bool		derived_done = false;

	flush_trial_refusals();
	SIFT_LINEAR_WALK(arm_w, list_length(arms));
	foreach_ptr(ArmPrice, a, arms)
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
		const ArmPrice *winner = NULL;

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
					if (a->used && OidIsValid(a->candidate_oid) && winner == NULL)
						winner = a;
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
			const ArmPrice *w = (!a->used && winner != NULL && OidIsValid(a->candidate_oid) &&
								 strcmp(winner->name, a->name) == 0) ? winner : NULL;

			SIFT_WALK_STEP(rep_w);
			agg_report_arm(a->name, arm_why(a), arm_detail(a), a->used, priced ? a->scan : 0, priced ? a->normal : -1, a, w);
		}
	}
	list_free(used_oids);
	list_free(used_ams);
	return top != NIL;
}

static void
set_explain_refusals(void)
{
	sift_explain_refusals = notice_refusals || count_refusals || explaining;
}

static void
reset_arms_state(void) { arms = trial_refusals = NIL; trial_depth = 0; cur_query_level = 1; }

/* the context that holds the notes or the arms is gone: whatever the end of the transaction did, nothing points into it */
static void
forget_cx(void *arg)
{
	if (arg == explain_cx) { explain_cx = NULL; explained = NIL; executed_preagg_oids = NIL; explaining = false; }
	if (arg == arms_cx) { arms_cx = NULL; reset_arms_state(); noticing = false; }
	if (arg == watched_cx) watched_cx = NULL;
	set_explain_refusals();
}

static MemoryContext
watched(void)
{
	MemoryContext cx = CurrentMemoryContext;
	MemoryContextCallback *cb;

	sift_xact_touch();
	if (cx == watched_cx)
		return cx;
	cb = MemoryContextAlloc(cx, sizeof(MemoryContextCallback));
	*cb = (MemoryContextCallback) {.func = forget_cx, .arg = cx};
	MemoryContextRegisterResetCallback(cx, cb);
	return watched_cx = cx;
}

/* the statement EXPLAIN (SIFT) was given to is planned: its refusals are kept until the plan is printed */
void
agg_explain_begin(void)
{
	explaining = true; explained = NIL; executed_preagg_oids = NIL; reset_arms_state();
	explain_cx = arms_cx = watched();
	set_explain_refusals();
}

void
sift_agg_note_preagg_used(Oid index_oid)
{
	MemoryContext old;

	if (explain_cx == NULL || !OidIsValid(index_oid))
		return;
	old = MemoryContextSwitchTo(explain_cx);
	executed_preagg_oids = list_append_unique_oid(executed_preagg_oids, index_oid);
	MemoryContextSwitchTo(old);
}

void
agg_refusals_begin(void)
{
	if (explaining || why_store != NULL || !(notice_refusals || count_refusals))
		return;
	noticing = true; reset_arms_state();
	arms_cx = watched();
}

void
agg_explain_planned(const PlannedStmt *ps)
{
	if (!explaining && !noticing)
		return;
	why_arms(ps);
	reset_arms_state(); arms_cx = NULL; explaining = noticing = false;
	set_explain_refusals();
}

/* the refusals of the plan for its report; the next statement starts with none */
List *
agg_explain_take(void)
{
	List	   *notes;

	agg_explain_planned(NULL);
	if (executed_preagg_oids != NIL && explained != NIL && explain_cx != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(explain_cx);
		List	   *kept = NIL;

		foreach_ptr(SiftRefusalNote, n, explained)
			if (!(n->slug != NULL && strcmp(n->slug, "cost") == 0 &&
				  OidIsValid(n->candidate_oid) && list_member_oid(executed_preagg_oids, n->candidate_oid)))
				kept = lappend(kept, n);
		MemoryContextSwitchTo(old);
		notes = kept;
	}
	else
		notes = explained;
	explained = NIL;
	executed_preagg_oids = NIL;
	explain_cx = NULL;
	return notes;
}

/* an error in the middle of a plan leaves the list in a context that is gone */
static void
forget_arms(void)
{
	explained = NIL; executed_preagg_oids = NIL; explaining = noticing = false; reset_arms_state();
	explain_cx = arms_cx = NULL;
	set_explain_refusals();
}

static void
forget_arms_xact(XactEvent event, void *arg) { if (event == XACT_EVENT_ABORT) forget_arms(); }

static void
forget_arms_subxact(SubXactEvent event, SubTransactionId my_subid, SubTransactionId parent_subid, void *arg) { if (event == SUBXACT_EVENT_ABORT_SUB) forget_arms(); }

typedef bool (*PlanTest) (const Plan *p, Oid amoid);

/* an index, index-only or bitmap scan of the access method, or a node that aggregates from one */
static bool
reads_index(const Plan *p, Oid amoid)
{
	switch (nodeTag(p))
	{
		case T_IndexScan:
			return get_rel_relam(((const IndexScan *) p)->indexid) == amoid;
		case T_IndexOnlyScan:
			return get_rel_relam(((const IndexOnlyScan *) p)->indexid) == amoid;
		case T_BitmapIndexScan:
			return get_rel_relam(((const BitmapIndexScan *) p)->indexid) == amoid;
		case T_CustomScan:
			return sift_is_agg_scan((const CustomScan *) p);
		default:
			return false;
	}
}

static bool
agg_scan(const Plan *p, Oid amoid)
{
	return IsA(p, CustomScan) && sift_is_agg_scan((const CustomScan *) p);
}

static bool
aggregates(const Plan *p, Oid amoid)
{
	return IsA(p, Agg) || IsA(p, Group) || agg_scan(p, amoid);
}

/* does a node of the plan pass test anywhere, in a child, a subquery or an initplan? */
static bool
plan_has(const Plan *p, const List *subplans, PlanTest test, Oid amoid)
{
	List	   *kids = NIL;

	if (p == NULL)
		return false;
	if (test(p, amoid))
		return true;
	switch (nodeTag(p))
	{
		case T_Append:
			kids = ((const Append *) p)->appendplans;
			break;
		case T_MergeAppend:
			kids = ((const MergeAppend *) p)->mergeplans;
			break;
		case T_BitmapAnd:
			kids = ((const BitmapAnd *) p)->bitmapplans;
			break;
		case T_BitmapOr:
			kids = ((const BitmapOr *) p)->bitmapplans;
			break;
		case T_SubqueryScan:
			if (plan_has(((const SubqueryScan *) p)->subplan, subplans, test, amoid))
				return true;
			break;
		case T_CustomScan:
			kids = ((const CustomScan *) p)->custom_plans;
			break;
		default:
			break;
	}
	foreach_ptr(Plan, k, kids)
		if (plan_has(k, subplans, test, amoid))
			return true;
	foreach_node(SubPlan, sp, p->initPlan)
		if (plan_has(list_nth(subplans, sp->plan_id - 1), subplans, test, amoid))
			return true;
	return plan_has(p->lefttree, subplans, test, amoid) || plan_has(p->righttree, subplans, test, amoid);
}

static bool
plan_stmt_reads_sift_index(const PlannedStmt *ps, Oid amoid)
{
	return plan_has(ps->planTree, ps->subplans, reads_index, amoid);
}

/* is a table of the statement a sift_table, or has it a sift_col index? */
static bool
tables_have_source(const PlannedStmt *ps, Oid amoid)
{
	foreach_node(RangeTblEntry, rte, ps->rtable)
	{
		Relation	rel;
		bool		found;

		if (rte->rtekind != RTE_RELATION)
			continue;
		rel = table_open(rte->relid, AccessShareLock);
		found = rel->rd_rel->relam == sift_catalog()->tbl_am;
		foreach_oid(ix, RelationGetIndexList(rel))
			found |= get_rel_relam(ix) == amoid;
		table_close(rel, AccessShareLock);
		if (found)
			return true;
	}
	return false;
}

static void
why_index_arm(RawStmt *raw, const char *sql, const PlannedStmt *ps, const Oid *ptypes, int nparams, ParamListInfo params)
{
	Oid			amoid = sift_catalog()->col_am;
	int			nest;
	PlannedStmt *again = NULL;

	if (!OidIsValid(amoid) || ps->commandType != CMD_SELECT)
		return;
	if (plan_has(ps->planTree, ps->subplans, aggregates, amoid) ? plan_has(ps->planTree, ps->subplans, agg_scan, amoid) : plan_stmt_reads_sift_index(ps, amoid))
	{
		agg_report("index", AGG_REFUSE_NONE, NULL, true, ps->planTree->total_cost, -1);
		return;
	}
	if (!tables_have_source(ps, amoid))
	{
		agg_report("index", AGG_REFUSE_NO_SOURCE, NULL, false, 0, -1);
		return;
	}
	if (plan_has(ps->planTree, ps->subplans, aggregates, amoid))
	{
		agg_report(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_OTHER, NULL, false, 0, -1);
		return;
	}
	nest = NewGUCNestLevel();
	PG_TRY();
	{
		(void) set_config_option("enable_seqscan", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
		foreach_ptr(PlannedStmt, p2, pg_plan_queries(pg_analyze_and_rewrite_fixedparams(copyObject(raw), sql, ptypes, nparams, NULL), sql, CURSOR_OPT_PARALLEL_OK, params))
			if (p2->commandType == CMD_SELECT)
				again = p2;
	}
	PG_FINALLY();
	{
		AtEOXact_GUC(false, nest);
	}
	PG_END_TRY();
	if (again != NULL && plan_stmt_reads_sift_index(again, amoid))
		agg_report("index", AGG_REFUSE_COST, NULL, false, again->planTree->total_cost, ps->planTree->total_cost);
	else
		agg_report("index", AGG_REFUSE_WHERE, NULL, false, 0, -1);
}

static void
why_select(RawStmt *raw, const char *sql, const PlannedStmt *ps, const Oid *types, int ntypes, ParamListInfo params)
{
	ExecCheckPermissions(ps->rtable, ps->permInfos, true);
	why_scope_placed(ps);
	if (!why_arms(ps) && tuplestore_tuple_count(why_store) == 0)
		why_index_arm(raw, sql, ps, types, ntypes, params);
	why_scope_arm(ps);
}

Datum
sift_agg_explain_why(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	char	   *sql = text_to_cstring(PG_GETARG_TEXT_PP(0));
	bool		saved = sift_explain_refusals;
	List	   *trees = pg_parse_query(sql),
			   *queries;
	RawStmt    *raw,
			   *again_raw;

	if (list_length(trees) != 1 || !(IsA((raw = linitial_node(RawStmt, trees))->stmt, SelectStmt) || IsA(raw->stmt, ExecuteStmt)))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift.explain_why takes one SELECT statement or the EXECUTE of a prepared one"),
						errhint("Pass the text of a single SELECT, without a second statement; the SELECT of an INSERT, CREATE TABLE AS or a DELETE is explained by itself.")));
	InitMaterializedSRF(fcinfo, 0);
	PG_TRY();
	{
		why_store = rsi->setResult;
		why_desc = rsi->setDesc;
		if (why_desc->natts == WHY_NCOLS - 1)
			sift_api_check_desc(why_desc, why_types_51, WHY_NCOLS - 1, WHY_NCOLS - 1);
		else
			sift_api_check_desc(why_desc, why_types, WHY_NCOLS, WHY_NCOLS);
		arms_cx = CurrentMemoryContext;
		arms = NIL;
		sift_explain_refusals = true;
		if (IsA(raw->stmt, ExecuteStmt))
			sift_agg_why_execute((const ExecuteStmt *) raw->stmt, sql, why_select);
		else
		{
			again_raw = copyObject(raw);	/* analysis rewrites the sub-selects of the tree in place */
			queries = pg_analyze_and_rewrite_fixedparams(raw, sql, NULL, 0, NULL);
			foreach_ptr(PlannedStmt, ps, pg_plan_queries(queries, sql, CURSOR_OPT_PARALLEL_OK, NULL))
				if (ps->commandType == CMD_SELECT)
					why_select(again_raw, sql, ps, NULL, 0, NULL);
		}
	}
	PG_FINALLY();
	{
		sift_explain_refusals = saved;
		why_store = NULL;
		forget_arms();
	}
	PG_END_TRY();
	return (Datum) 0;
}

static void assign_notice(bool newval, void *extra) { sift_explain_refusals = newval || count_refusals || explaining; }
static void assign_count(bool newval, void *extra) { sift_explain_refusals = newval || notice_refusals || explaining; }

void
sift_agg_refuse_init(void)
{
	sift_xact_callback(forget_arms_xact, NULL);
	sift_subxact_callback(forget_arms_subxact, NULL);
	DefineCustomBoolVariable("sift.explain_refusals",
							 "Reports as a notice why a query kept the normal plan instead of Custom Scan (SiftAgg): the first reason each candidate path gave up for.",
							 NULL, &notice_refusals, false, PGC_USERSET, 0, NULL, assign_notice, NULL);
	DefineCustomBoolVariable("sift.count_refusals",
							 "Counts in sift.stats() why queries kept the normal plan (refused.<slug>, limit.<id>), without the notice of sift.explain_refusals.",
							 NULL, &count_refusals, false, PGC_SUSET, 0, NULL, assign_count, NULL);
}

const char *
sift_agg_refusal_cat_name(SiftAggRefusalCat cat)
{
	static const char *const names[] = {"shape", "eval-order", "budget", "child-unavailable"};
	return (unsigned) cat < lengthof(names) ? names[cat] : "shape";
}

void
sift_agg_arm_refused_cat(const char *arm, AggRefusal why, SiftAggRefusalCat cat, const char *detail)
{
	ArmPrice   *a;
	if (!noting_arms())
		return;
	a = arm_of(arm);
	if (a->why != AGG_REFUSE_NONE && a->detail != NULL)
		return;
	a->why = why;
	a->detail = MemoryContextStrdup(arms_cx, detail != NULL ? psprintf("%s: %s", sift_agg_refusal_cat_name(cat), detail) : sift_agg_refusal_cat_name(cat));
	a->of_shape = false;
	a->why_rows = INFINITY;
}

const char *sift_agg_limit_name(int lim) { return limit_names[lim]; }

/* The row i (from 1) of the registry for sift.help(); false past the last */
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
