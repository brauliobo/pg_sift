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

extern SiftScopeInput *sift_f2s_snapshot(Relation rel, uint64 *version);
extern void sift_f2s_capture(SiftScopeCursor *scan, const SiftManifestRead *mr, uint32 flags);
extern uint32 sift_f2s_cursor_find(SiftScopeCursor *scan, uint32 g);
struct SiftScopeDimPlan;
extern void sift_f2s_scan(SiftScopeCursor *scan, SiftScopeBuild *b, int excl_leaf,
						  const struct SiftScopeDimPlan *dims, uint32 first, uint32 end, SiftMemTracker *mem);

/* The bytes of a summary object: in memory up to limit, in an LZ4-compressed temp pool past it */
typedef struct ScopeObjectOutput
{
	SiftScopePool pool;
	uint64		limit;
} ScopeObjectOutput;

typedef SiftManifestScopeRef (*ScopeBuilder) (Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap);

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

extern void sift_f2s_diff_parts(Relation rel, const SiftScopeMeta *old, const SiftManifestRead *mr, SiftF2PartDiff *d);
extern void sift_f2s_diff_parts_with_mode(Relation rel, const SiftScopeMeta *old, const SiftManifestRead *mr, bool allow_v3_skip,
										  SiftF2PartDiff *d);
extern bool sift_f2s_plan_deltas_unread(Relation base, Relation index, const struct SiftScopeMeta *meta,
										const struct SiftPlanSnapshot *plan, uint64 min_absorb);
extern void sift_f2s_diff_deltas(Relation rel, const SiftF2Store *store, const struct SiftF2ScopeCfg *sc, const struct SiftScopeMeta *old,
								 const SiftManifestRead *mr, SiftF2PartDiff *d);
extern struct SiftScopeAbsorbed *sift_f2s_absorb(struct SiftF2ScopeParts *p, Relation rel, const SiftF2PartDiff *diff, SiftScopeRowHits *hits);
extern void sift_f2s_absorb_deltas(struct SiftF2ScopeParts *p, struct SiftScopeAbsorbed *a, FullTransactionId horizon, SiftScopeRowHits *hits);
extern void sift_f2s_moved(struct SiftF2ScopeParts *p, struct SiftF2ScopeSlot *s, uint64 *rows, uint32 n, SiftScopeRowHits *hits);

/* Writes one scope summary part through the BAS_BULKWRITE ring and registers it for orphan reclaim on abort */
extern SiftManifestScopeRef sift_f2s_write_sections(Relation rel, int ord, const SiftSecInput *sec, int nsec,
												   uint64 gen, uint32 nkeys, SiftPartDesc *part);
struct SiftDerivedLedger;
struct SiftUncommittedGuard;
extern bool sift_scope_relocate_tail(Relation index, const struct SiftDerivedLedger *previous,
									 struct SiftUncommittedGuard *guard, uint64 skip_gen_from);
/* The object packed into the part of a summary; old_ctree: the summary it replaces, whose chunks that did not change are copied as they are */
extern bool sift_f2s_input_buildable(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftManifestRead *mr, Snapshot snap, SiftScopeInput *input);
/* What the decisions of a build read of the leaves: whether each reads as the cubes need, and its rows, NULLs and zones; of the parts, or of the rows a build is about to write */
typedef struct SiftF2sShapes
{
	void	   *arg;
	bool		(*direct) (void *arg, int leaf);
	void		(*shape) (void *arg, int leaf, SiftF2LeafShape *sh);
} SiftF2sShapes;

/* build_par.c: the build by the participants of a parallel index build; NULL from begin, or false from a step, when the leader builds alone */
typedef struct SiftF2ScopePar SiftF2ScopePar;
struct SiftScopeDimPlan;
extern SiftF2ScopePar *sift_f2s_par_begin(const SiftScopeStorage *storage, Relation heap, const SiftF2ScopeCfg *cfg, const SiftScopePairMap *pm, SiftScopeInput *input, Snapshot snap, Size sort_bytes);

/* build_fused_par.c: Phase 3 parallel scope merge barrier inside parallel ranged index builds */
struct SiftF2BuildRange;
struct SiftF2BuildRangeOut;
extern void sift_f2_scope_fuse_par_leader(SiftF2ScopeFuse *fz, SharedFileSet *sfs, dsa_area *dsa,
										  const struct SiftF2BuildRange *ranges,
										  const struct SiftF2BuildRangeOut *range_out,
										  int nranges, bool concurrent);
extern void sift_f2_scope_fuse_par_worker(void *fuse_shm, SharedFileSet *sfs, dsa_area *dsa);
extern void sift_f2_scope_fuse_par_cleanup(void *fuse_shm, dsa_area *dsa);

#endif							/* SIFT_F2_SCOPE_BUILD_INT_H */
