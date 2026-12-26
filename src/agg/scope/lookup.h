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

#endif							/* SIFT_AGG_SCOPE_LOOKUP_H */
