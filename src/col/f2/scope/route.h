/*
 * col/f2/scope/route.h - a summary as the router of a scan: the granules of each part that may hold a row of a queried key (the scan reads no other). For a statement the cubes cannot answer
 * (a filter on leaves the cubes do not hold, a join the summary does not serve) that still reads the facts of one key.
 */
#ifndef SIFT_F2_SCOPE_ROUTE_H
#define SIFT_F2_SCOPE_ROUTE_H

#include "access/relscan.h"

#include "col/scope/scope.h"
#include "col/f2/cube/mask.h"
#include "col/f2/scope/storage.h"
#include "col/col.h"

typedef struct SiftScopeRoutePart
{
	uint64		part_gen;
	uint32		base;			/* the global number of this run's first granule in the mask */
	uint32		phys_first;		/* physical granule index in part_gen where this run starts */
	uint32		ngranules;
	bool		wanted;
} SiftScopeRoutePart;

typedef struct SiftScopeRouter
{
	SiftScopeReadMask mask;
	uint32		nparts;
	uint32		parts_touched;
	SiftScopeRoutePart *parts;	/* ascending by (part_gen, phys_first); a part the summary does not name (written since) is read whole, and so is every slab */
} SiftScopeRouter;

/*
 * The router of the keys (ascending, distinct) of scope ord of rel (a sift_col index or a sift_table) as the snapshot sees it, in mcxt; NULL when the scope has no summary the statement may read, the
 * journal cannot say which members changed, or the keys take more than 60% of the granules (a router prunes little then): the scan reads every granule.
 */
extern SiftScopeRouter *sift_f2_scope_build_router_storage(const SiftScopeStorage *storage, int ord, Snapshot snap, const int64 *keys, uint32 nkeys, SiftKeyMap *km,
														const SiftScopeSpan *span, MemoryContext mcxt);
extern bool sift_f2_scope_probe_members(const SiftScopeStorage *storage, int ord, Snapshot snap,
										const int64 *keys, uint32 nkeys, const int64 *members, uint32 nmembers, bool *keep);
extern SiftScopeRouter *sift_f2_scope_build_router(Relation rel, int ord, Snapshot snap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, const SiftScopeSpan *span, MemoryContext mcxt);
extern SiftScopeRouter *sift_f2_scope_build_member_router_storage(const SiftScopeStorage *storage, int ord, Snapshot snap, const int64 *members, uint32 nmembers, MemoryContext mcxt);

/*
 * The router of a scan that keeps the rows of some members of a scope (an IN list of its member column among preds: ascending codes of an integer member, NULLs no member): the granules the summary
 * names for the keys of the members, and for a member of no key those whose member zone holds it; NULL when no scope of rel routes such a list (no summary, no pairs kept with it, a column delta on
 * its leaves) or the members take more than 60% of the granules. A part the summary does not name and every slab are read whole.
 */
extern SiftScopeRouter *sift_f2_scope_member_router(Relation rel, Snapshot snap, const SiftColPred *preds, int npreds, MemoryContext mcxt);

extern uint32 sift_scope_router_nparts(const SiftScopeRouter *r);
extern uint32 sift_scope_router_part_ngranules(const SiftScopeRouter *r, uint64 part_gen);
extern bool sift_scope_router_equal(const SiftScopeRouter *a, const SiftScopeRouter *b);
extern const SiftScopeRouter *sift_scope_router_intersect(const SiftScopeRouter *a, const SiftScopeRouter *b, MemoryContext cx);
extern bool sift_scope_router_wants_part(const SiftScopeRouter *r, uint64 part_gen);
extern int sift_scope_router_filter_spans(const SiftScopeRouter *r, uint64 part_gen, uint32 spans[][2], int nspans);
extern bool sift_scope_router_sparse(const SiftScopeRouter *r, uint64 part_gen, uint32 ngranules);
extern uint32 sift_scope_router_part_granules(const SiftScopeRouter *r, uint64 part_gen, uint32 ngranules, uint32 *out, uint32 max);
extern bool sift_scope_router_wants(const SiftScopeRouter *r, uint64 part_gen, uint32 granule);

/* The scan reads only the granules of the router (it must outlive the scan; NULL: every one); call it after the rescan */
extern void sift_f2_scan_set_scope_router(IndexScanDesc scan, const SiftScopeRouter *router);

#endif							/* SIFT_F2_SCOPE_ROUTE_H */
