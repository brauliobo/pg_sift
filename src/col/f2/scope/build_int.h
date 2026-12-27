/*
 * col/f2/scope/build_int.h - what the build (build.c) and the refresh (refresh.c, prebuilt.c) of the summaries of a scope share: the object a summary is written to, the spec of a build, the
 * full build of one scope and the commit that publishes summaries.
 */
#ifndef SIFT_F2_SCOPE_BUILD_INT_H
#define SIFT_F2_SCOPE_BUILD_INT_H

#include "storage/buffile.h"
#include "storage/sharedfileset.h"
#include "utils/dsa.h"

#include "core/memtrack.h"

#include "col/f2/cube/int.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/refresh_policy.h"

typedef struct SiftScopeInputPart
{
	SiftPartDesc d;
	uint64		part_id;
	uint32		base;
} SiftScopeInputPart;

typedef struct SiftScopeInput
{
	FileSet		files;
	SiftScopeInputPart local[12];
	bool		has_l0;
	uint32		nparts;
	uint32		granules;
	uint32		ndistinct_parts;
	uint64		first_part_id;
	uint64		last_part_id;
	uint64		rows;
	uint64		pages;
	uint64		max_gen;
	bool		multi_part_ids;
	const struct SiftScopeInput *frontier;	/* a staged build summarizes this prefix of frontier and takes its shape from all of it */
} SiftScopeInput;

typedef struct SiftScopeLeafStats
{
	SiftF2LeafShape shape;
	int64		prev;
	int64		min;
	int64		max;
	bool		dimension;
	bool		shape_needed;
	bool		range;
	bool		started;
	bool		inexact;
	bool		present;
	bool		absent;
} SiftScopeLeafStats;

typedef struct SiftScopeCursor
{
	SiftScopeInput *input;
	BufFile    *file;
	MemoryContext cx;
	Relation	rel;
	Relation	heap;
	SiftF2Store *store;
	const SiftF2ScopeCfg *cfg;
	Snapshot	snap;
	SiftScopePairMap *pm;
	SiftF2ScopeParts *part;
	SiftScopeLeafStats *stats;
	SiftScopePartSource source;
	Size		peak;
#ifdef SIFT_TESTING
	uint32		descriptors;
	uint32		max_parts;
	uint64		granule_visits;
#endif
	uint32		samples;
	uint64		dim_zones;
	uint32		opened;
	uint32		windows;
	uint32		max_window;
	uint64		directory_bytes;
	uint64		zone_bytes;
	uint32		index;
	uint32		next;
} SiftScopeCursor;

#ifdef SIFT_TESTING
static inline void
sift_f2s_note_window(SiftScopeCursor *scan)
{
	const Size	used = MemoryContextMemAllocated(scan->cx, true);

	scan->peak = Max(scan->peak, used);
}
#endif

struct SiftScopeDimPlan;

/* The parts of the manifest against those a summary names: the named ones that are gone, the ones added since, and their rows */
typedef struct SiftF2PartDiff
{
	uint64	   *retired;
	uint32		nretired;
	uint32		nbridged;
	SiftScopeNewPart *added;
	uint64	   *added_bytes;
	uint32		nadded;
	uint32		min_added;
	uint32		nkept;
	uint64		added_rows;
	uint64		bridged_rows;
	uint64		kept_rows;
	uint64		unmerged_rows;
	uint64		absorbable_rows;	/* the deleted rows of kept parts no snapshot sees that the summary counts (sift_f2s_absorbable_rows) */
	uint64	   *absorbing;		/* the partitions of those rows and of the column deltas below, ascending */
	uint32		nabsorbing;
	uint32		delta_partitions;	/* the partitions with settled column deltas the summary has not read (sift_f2s_diff_deltas) */
	bool		partial;
	bool		no_v3_skip;
} SiftF2PartDiff;

struct SiftDerivedLedger;
struct SiftUncommittedGuard;
extern bool sift_scope_relocate_tail(Relation index, const struct SiftDerivedLedger *previous,
									 struct SiftUncommittedGuard *guard, uint64 skip_gen_from);

struct SiftScopeDimPlan;

/* build_fused_par.c: Phase 3 parallel scope merge barrier inside parallel ranged index builds */
struct SiftF2BuildRange;
struct SiftF2BuildRangeOut;

#endif							/* SIFT_F2_SCOPE_BUILD_INT_H */
