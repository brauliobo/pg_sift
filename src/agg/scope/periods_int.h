/*
 * agg/scope/periods_int.h - private interface between periods.c and periods_case.c.
 */
#ifndef SIFT_AGG_SCOPE_PERIODS_INT_H
#define SIFT_AGG_SCOPE_PERIODS_INT_H

#include "agg/scope/scope.h"

/* One side of the interval of the time leaf an arm keeps: the bound, and whether the bound itself is out */
typedef struct PeriodBound
{
	bool		has;
	bool		strict;
	Datum		v;
} PeriodBound;

typedef struct PeriodSpan
{
	PeriodBound lo;
	PeriodBound hi;
	FmgrInfo	cmp;
	bool		empty;
} PeriodSpan;

typedef struct CaseShiftSpec
{
	const Node *orig;
	const CaseExpr *ce;
	bool		has_iv;
	bool		neg_iv;
	bool		text_to_date;
	const Var  *iv_var;
	const Const *iv_const;
	Oid			final_type;
	Oid			final_coll;
} CaseShiftSpec;

extern bool sift_agg_scope_period_label_type_ok(Oid type, Oid coll);
extern bool sift_agg_scope_period_values_label(const ScopePlan *p, const Node *n);
extern int	sift_agg_scope_norm_span(const PeriodSpan *in, Oid time_type, PeriodSpan *out);
extern bool sift_agg_scope_period_case_label(const ScopePlan *p, const Node *n);
extern bool sift_agg_scope_period_same_labels(const List *a, const List *b);
extern int	sift_agg_scope_refine_case_label(const ScopePlan *p, const List *vrow, const Node *e,
											 Oid time_type, Oid cmp_proc, int max_p, int cur_out,
											 List *cur_spans, List *cur_labels,
											 List **next_spans_out, List **next_labels_out);

#endif							/* SIFT_AGG_SCOPE_PERIODS_INT_H */
