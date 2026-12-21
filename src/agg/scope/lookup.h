/*
 * agg/scope/lookup.h - deferred unique lookup joins over retained scope keys
 * (fact scope dimensions and/or lateral jsonb_each map keys): the scope summary
 * aggregates by retained scope keys first, joins the unique lookup table(s),
 * and combines mergeable aggregate states.
 */
#ifndef SIFT_AGG_SCOPE_LOOKUP_H
#define SIFT_AGG_SCOPE_LOOKUP_H

#include "postgres.h"

#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"

#define SCOPE_LOOKUP_MAX_KEYS		8
#define SIFT_SCOPE_LOOKUP_MAX_ROWS	16384

typedef enum ScopeLookupKeyKind
{
	SCOPE_LKEY_DIM_INT = 0,
	SCOPE_LKEY_DIM_DICT = 1,
	SCOPE_LKEY_MAP_KEY = 2,
	SCOPE_LKEY_MEMBER = 3
} ScopeLookupKeyKind;

typedef struct ScopeLookupKey
{
	uint8		kind;
	int			dim;
	Oid			type;
	Oid			coll;
	AttrNumber	pk_att;
	AttrNumber	fk_att;
	Oid			opno;
	const EquivalenceClass *ec;
} ScopeLookupKey;

typedef struct ScopeLookupJoin
{
	bool		left;
	int			nkeys;
	ScopeLookupKey keys[SCOPE_LOOKUP_MAX_KEYS];
	int			nout;
	List	   *out_exprs;
} ScopeLookupJoin;

typedef struct ScopeLookupGroup
{
	Expr	   *expr;
	Oid			type;
	Oid			coll;
	int			lookup;
	int			attr;
	bool		is_key;
	bool		has_map_key;
} ScopeLookupGroup;

typedef struct ScopeLookupRel
{
	RelOptInfo *rel;
	bool		left;
	int			nkeys;
	ScopeLookupKey keys[SCOPE_LOOKUP_MAX_KEYS];
} ScopeLookupRel;

struct SiftScopeOps;
struct SiftScopeSemi;
struct ScopePlan;

extern bool sift_agg_scope_try_deferred_lookup(const struct SiftScopeOps *scope, PlannerInfo *root,
											   RelOptInfo *input_rel, RelOptInfo *out, GroupPathExtraData *extra,
											   const struct SiftScopeSemi *semi);
extern bool sift_agg_scope_compile_lookup_group(struct ScopePlan *p, Node *g, int *slot_out);
extern int	sift_agg_scope_lookup_out_col(const struct ScopePlan *p, const Node *n);
extern bool sift_agg_scope_add_lookup_out_exprs(struct ScopePlan *p, RelOptInfo *out, GroupPathExtraData *extra);
extern bool sift_agg_scope_compile_lookups(struct ScopePlan *p);
extern bool sift_agg_scope_finalize_lookups(struct ScopePlan *p);
extern List *sift_agg_scope_lookup_paths(struct ScopePlan *p);
extern Cost sift_agg_scope_lookup_cost(const struct ScopePlan *p, double out_rows);
extern bool sift_agg_scope_lookup_group_rows(const struct ScopePlan *p, Node *expr, double *dim);

#endif							/* SIFT_AGG_SCOPE_LOOKUP_H */
