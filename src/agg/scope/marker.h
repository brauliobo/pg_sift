/*
 * agg/scope/marker.h - the scope conjunct of a scan of Sift Aggregate: the testing marker sift.in_scope(index, key_name, fk, key or keys) among the quals of the relation an index of it scans is read
 * as the list of the members the pairs give the keys under the snapshot, the granules of the keys when the format routes the scan (SiftScopeOps.key_members); a marker that stays an ordinary
 * filter says why (EXPLAIN: Scope Fallback, or Scope Filter Left beside a marker that is read).
 */
#ifndef SIFT_AGG_SCOPE_MARKER_H
#define SIFT_AGG_SCOPE_MARKER_H

#include "postgres.h"

#include "commands/explain.h"
#include "nodes/execnodes.h"

#include "agg/engine.h"

struct V6Plan;

typedef struct SiftV6Marker
{
	int			ord;			/* the scope the marker reads (-1: none) */
	int			member_col;		/* the index column of the member */
	Const	   *keys;			/* int8 or int8[] */
	const char *why;			/* why a marker of the scan stays a filter while none is read (NULL: none stays) */
	const char *left;			/* why a marker stays a filter beside the one that is read */
	Expr	   *qual;			/* the run's: the members as a qual of indexqual */
	const struct SiftScopeRouter *router;
	int64		members;
	int64		units_skipped;
} SiftV6Marker;

/* The marker of a clause of the relation taken into p->spec.marker (true: the scan decides the clause), or the reason it stays a filter; the reasons of the markers of the joins of the relation */
extern bool sift_v6_marker_take(struct V6Plan *p, const RestrictInfo *ri);
extern void sift_v6_marker_joins(struct V6Plan *p);

extern List *sift_v6_marker_pack(const SiftV6Marker *m);
extern SiftV6Marker *sift_v6_marker_unpack(const List *l);

/* The run: the members of the keys as a qual of spec->indexqual and the router of the scan (NULL: none) */
extern void sift_v6_marker_begin(SiftV6Spec *spec, EState *estate, int eflags);
extern const struct SiftScopeRouter *sift_v6_marker_router(const SiftV6Spec *spec);
extern void sift_v6_marker_explain(const SiftV6Marker *m, Oid indexoid, ExplainState *es);

#endif							/* SIFT_AGG_SCOPE_MARKER_H */
