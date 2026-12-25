/*
 * agg/qual/qual.h - the quals of the aggregate scan that no operator class of sift_col has: <> on any column and NOT LIKE '%literal%' on a text column. The scan keys of the other quals
 * come from the operator class (ExecIndexBuildScanKeys); these keys carry the strategies COL_STRAT_NE and COL_STRAT_NOT_LIKE of col/am/preds.h, which scan_preds turns into the
 * predicates SIFT_COLOP_NE and SIFT_COLOP_NOTCONTAINS. A LIKE of the class is taken only when its pattern is exactly '%literal%', so that the leaf decides it and no row needs a second look.
 */
#ifndef SIFT_AGG_QUAL_QUAL_H
#define SIFT_AGG_QUAL_QUAL_H

#include "postgres.h"

#include "access/skey.h"
#include "nodes/execnodes.h"
#include "nodes/primnodes.h"
#include "utils/rel.h"

/* COL_STRAT_NE or COL_STRAT_NOT_LIKE when opno is the negator of an equality or of LIKE of the opfamily, else 0 */
extern int	sift_agg_qual_private_strategy(Oid opno, Oid opfamily);

/* Whether the pattern of a LIKE is '%literal%' (no other wildcard, a literal of at least SIFT_LIKE_INFIX_MIN bytes) in an encoding where the leaf's bytes decide it */
extern bool sift_agg_qual_like_exact(const Const *pattern);

/*
 * The scan keys of the quals (clauses of the form index var op constant, over INDEX_VAR attributes of index) of the aggregate scan, as an index scan holds them, then those of the jsonb quals
 * (SiftAggSpec.jsonqual), in one array: the keys that read a parameter are in rtkeys, which point into it
 */
extern void sift_agg_qual_scankeys(PlanState *ps, List *jsonqual, Relation index, List *quals, int extra, ScanKey *keys, int *nkeys, IndexRuntimeKeyInfo **rtkeys, int *nrt);

/* The scan keys of the jsonb quals of the index or the sift_table reloid written at keys[*nkeys], which has room for list_length(jsonqual) more (agg/qual/jsonb.c) */
extern void sift_agg_json_append_scankeys(List *jsonqual, Oid reloid, bool is_table, ScanKey keys, int *nkeys);

/* The kinds of the elements of SiftAggSpec.jsonqual (agg/qual/jsonb.c): (kind, att, key, types) of a key's presence or JSON type, (kind, att, leaf, strategy, n) of a list's length */
#define JQ_EXISTS	1
#define JQ_TYPE		2
#define JQ_LENGTH	3

struct SiftAggRel;
struct SiftAggSpec;

/* Fast AST check: whether n mentions any jsonb value or virtual/system Var attribute. */
extern bool sift_agg_expr_has_jsonb(Node *n);

/*
 * Match a 2-arm OR clause of the form ($n IS [NOT] NULL OR other) (in either arm order) on a PARAM_EXTERN with !argisrow.
 * Returns the non-guard arm (and stores the NullTest in *guard_out when non-NULL), or NULL.
 */
extern Expr *sift_agg_qual_optional_param(const Expr *clause, NullTest **guard_out);

/* Evaluate a NullTest over a Const or PARAM_EXTERN against params; returns true and writes *result when decidable. */
extern bool sift_agg_qual_eval_null_test(const NullTest *guard, ParamListInfo params, bool *result);

/*
 * Specialize bound optional-parameter OR clauses (e.g. ($1 IS NULL OR col = ANY($1))) in the leading non-raising prefix of spec->vqual (before vqual_prune_n):
 * drops clauses whose constant null-test guard is true, and promotes clauses whose guard is false into indexqual / ext->where when indexable. Returns true if spec->vqual changed.
 */
extern bool sift_agg_qual_specialize_optional(struct SiftAggSpec *spec, Relation index, bool allow_ext_where);

/*
 * Plan-time counterpart of sift_agg_qual_specialize_optional: projects unbound optional-parameter OR clauses
 * (e.g. ($1 IS NULL OR col = ANY($1))) from spec->vqual (before vqual_prune_n) into *indexqual_out and *vqual_out
 * so derived preagg costing can see the resulting index quals for generic plans.
 */
extern bool sift_agg_qual_plan_optional(const struct SiftAggSpec *spec, Relation index, List **indexqual_out, List **vqual_out, int *prune_n_out);

/* jsonb_array_length of a declared list compared with an int4 constant, as an element of jsonqual (agg/qual/jsonb_len.c); NIL: the clause is no such comparison */
extern List *sift_agg_json_length_qual(const struct SiftAggRel *rel, const Expr *clause);
extern ScanKeyData sift_agg_json_length_key(const List *q);

#endif							/* SIFT_AGG_QUAL_QUAL_H */
