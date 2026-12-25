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
extern SiftF2ScopeParts *sift_f2s_cursor_part(SiftScopeCursor *scan, uint32 i);
extern void sift_f2s_cursor_begin_pass(SiftScopeCursor *scan);
extern void sift_f2s_cursor_close(SiftScopeCursor *scan);
extern void sift_f2s_cursor_source(SiftScopeCursor *scan);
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
extern SiftScopeDue sift_f2s_due(const SiftF2PartDiff *d, uint32 changed_pairs);
extern bool sift_f2s_diff_unchanged(const SiftF2PartDiff *d, uint32 changed_pairs);
extern bool sift_f2s_absorbs(uint32 smeta_flags);
extern uint64 sift_f2s_absorbable_rows(const SiftPartDesc *d, const struct SiftScopeAbsorbed *a, FullTransactionId horizon);
extern bool sift_f2s_plan_deltas_unread(Relation base, Relation index, const struct SiftScopeMeta *meta,
										const struct SiftPlanSnapshot *plan, uint64 min_absorb);
extern void sift_f2s_diff_deltas(Relation rel, const SiftF2Store *store, const struct SiftF2ScopeCfg *sc, const struct SiftScopeMeta *old,
								 const SiftManifestRead *mr, SiftF2PartDiff *d);
extern struct SiftScopeAbsorbed *sift_f2s_absorb(struct SiftF2ScopeParts *p, Relation rel, const SiftF2PartDiff *diff, SiftScopeRowHits *hits);
extern void sift_f2s_absorb_deltas(struct SiftF2ScopeParts *p, struct SiftScopeAbsorbed *a, FullTransactionId horizon, SiftScopeRowHits *hits);
extern void sift_f2s_moved(struct SiftF2ScopeParts *p, struct SiftF2ScopeSlot *s, uint64 *rows, uint32 n, SiftScopeRowHits *hits);
extern void sift_f2s_part_shape(Relation rel, const SiftPartDesc *d, uint32 part_id, uint32 *ngranules, uint64 *nrows);
/*
 * old patched with diff and the members of changed, or of the pairs that differ from then when then is not NULL, in one pass, written to a new part (*ref); of_old: the config with the maps
 * and measures old keeps. false when the changed members cannot be coded: the caller builds the summary again
 */
extern bool sift_f2s_refresh_write(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store, const SiftF2ScopeCfg *of_old, const SiftManifestRead *mr, Snapshot snap,
								   SiftScopeMeta *old, const SiftF2PartDiff *diff, SiftConnKeys *changed, SiftScopePairMap *pairs, SiftManifestScopeRef *ref, SiftPartDesc *summary);

extern SiftManifestScopeRef sift_f2s_write_root_header(Relation rel, int ord, ScopeChunkReader *old, const ScopeChunkTreeHdr *tree,
													   const char *hot, uint64 gen, uint32 nkeys);

extern void sift_f2s_obj_init(ScopeObjectOutput *obj, uint64 limit);
extern void sift_f2s_obj_close(ScopeObjectOutput *obj);
extern void sift_f2s_obj_append(void *arg, const void *bytes, uint64 len);
extern void sift_f2s_obj_read(void *arg, uint64 off, uint64 len, void *dst);
extern uint64 sift_f2s_obj_limit(void);
/* rel holds summaries no commit names yet: an abort before sift_f2s_unnamed_named leaves them to the orphan sweep, which it asks for */
extern void sift_f2s_unnamed_written(Relation rel);
/* A commit named the summaries of rel, or their blocks went back to the allocator */
extern void sift_f2s_unnamed_named(Relation rel);
/* Writes one scope summary part through the BAS_BULKWRITE ring and registers it for orphan reclaim on abort */
extern SiftManifestScopeRef sift_f2s_write_sections(Relation rel, int ord, const SiftSecInput *sec, int nsec,
												   uint64 gen, uint32 nkeys, SiftPartDesc *part);
struct SiftDerivedLedger;
struct SiftUncommittedGuard;
extern bool sift_scope_relocate_tail(Relation index, const struct SiftDerivedLedger *previous,
									 struct SiftUncommittedGuard *guard, uint64 skip_gen_from);
extern SiftManifestScopeRef sift_f2s_write_summary(Relation rel, int ord, const SiftSecInput *sec, uint64 gen, uint32 nkeys, SiftPartDesc *part);
/* Pre-compute publication admission check for scope writes. */
extern bool sift_f2s_reserve_publication(const SiftScopeStorage *storage, uint64 started);
/* The object packed into the part of a summary; old_ctree: the summary it replaces, whose chunks that did not change are copied as they are */
extern SiftManifestScopeRef sift_f2s_write_object(const SiftScopeStorage *storage, int ord, ScopeObjectOutput *obj, uint64 gen, uint32 nkeys, uint32 smeta_flags, ScopeChunkReader *old_ctree, const bool *chunk_dirty, bool prebuilt, SiftPartDesc *part, uint64 started);
extern bool sift_f2s_publish_borrowed_object(const SiftScopeStorage *storage, int ord, const SiftScopeMeta *old,
											 ScopeObjectOutput *out, uint32 smeta_flags, bool allow_borrow,
											 SiftManifestScopeRef *ref, SiftPartDesc *summary, uint64 started);
extern void sift_f2s_spec_init(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *sc, Snapshot snap, uint64 gen, SiftScopeBuildSpec *spec);
extern void sift_f2s_prepare_table_build(Relation heap, Relation index);
extern bool sift_f2s_input_buildable(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftManifestRead *mr, Snapshot snap, SiftScopeInput *input);
extern bool sift_f2s_buildable(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftManifestRead *mr, Snapshot snap);
extern SiftManifestScopeRef sift_f2s_build_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap);
/* one(...) in a memory context of its own: the reference to the part it wrote is all that stays */
extern SiftManifestScopeRef sift_f2s_build_scratch(ScopeBuilder one, Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap);
extern bool sift_f2s_commit_scopes(Relation rel, SiftManifestScopeRef *refs, int nrefs, volatile bool *committed);
extern SiftManifestScopeRef *sift_f2s_expect_refs(Relation rel, int nscope);
extern bool sift_f2s_commit_scopes_cas(Relation rel, SiftManifestScopeRef *refs, const SiftManifestScopeRef *expect, int nrefs);
/* What the decisions of a build read of the leaves: whether each reads as the cubes need, and its rows, NULLs and zones; of the parts, or of the rows a build is about to write */
typedef struct SiftF2sShapes
{
	void	   *arg;
	bool		(*direct) (void *arg, int leaf);
	void		(*shape) (void *arg, int leaf, SiftF2LeafShape *sh);
} SiftF2sShapes;

/* The rings, the clustering (cluster: its flags) and the leaf whose non-NULL rows go to the excluded cubes (returned, -1 for none) of a summary, set in cfg and spec */
extern int16 sift_f2s_decide(const SiftF2sShapes *shapes, SiftF2ScopeCfg *cfg, const SiftF2Store *store, uint32 cluster, SiftScopeBuildSpec *spec);
/* The clustering flags the granules of the parts bear out (STOR[STOR-SCOPE-03]) */
extern void sift_f2s_granule_done(SiftF2ScopeParts *p, SiftF2ScopeSlot *slot, uint32 g);

/* The bytes the builders of a summary take together: maintenance_work_mem, half of it when PostgreSQL's sort of the addresses holds the rest (the validation of a concurrent build) */
extern uint64 sift_f2s_build_mem(const SiftF2ScopeCfg *cfg);

/* build_par.c: the build by the participants of a parallel index build; NULL from begin, or false from a step, when the leader builds alone */
typedef struct SiftF2ScopePar SiftF2ScopePar;
struct SiftScopeDimPlan;
extern bool sift_f2s_par_maint_ok(const SiftScopeStorage *storage, Relation heap);
extern int	sift_f2s_par_bg_workers(const SiftScopeStorage *storage, Relation heap);
extern bool sift_f2s_par_defer_ok(const SiftScopeStorage *storage, Relation heap, int nmap_meas);
extern SiftF2ScopePar *sift_f2s_par_begin(const SiftScopeStorage *storage, Relation heap, const SiftF2ScopeCfg *cfg, const SiftScopePairMap *pm, SiftScopeInput *input, Snapshot snap, Size sort_bytes);
extern bool sift_f2s_par_maps(SiftF2ScopePar *par, const SiftF2Store *store, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps);
extern bool sift_f2s_par_build(SiftF2ScopePar *par, const SiftF2ScopeCfg *cfg, int excl_leaf, const SiftScopeBuildSpec *spec, const struct SiftScopeDimPlan *dim_plan, StringInfo out);
extern void sift_f2s_par_end(SiftF2ScopePar *par);

/* The summary of a concurrent build, validated: the prebuilt one patched with what changed since the first pass, or built again */
extern SiftManifestScopeRef sift_f2s_validate_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap);

/* build_fused_par.c: Phase 3 parallel scope merge barrier inside parallel ranged index builds */
struct SiftF2BuildRange;
struct SiftF2BuildRangeOut;
extern void sift_f2_scope_fuse_par_leader(SiftF2ScopeFuse *fz, SharedFileSet *sfs, dsa_area *dsa,
										  const struct SiftF2BuildRange *ranges,
										  const struct SiftF2BuildRangeOut *range_out,
										  int nranges, bool concurrent);
extern void sift_f2_scope_fuse_par_worker(void *fuse_shm, SharedFileSet *sfs, dsa_area *dsa);
extern void sift_f2_scope_fuse_par_cleanup(void *fuse_shm, dsa_area *dsa);
/* the code of key among the n sorted strings of a dictionary (the bytes of code c at off[c] .. off[c + 1]), -1 when absent (map_meas.c) */
extern int32 sift_scope_dict_code(uint32 n, const uint32 *off, const char *bytes, const char *key);
/* The string elements under the list leaf parent of the rows of granule g (columns want read): *n_out cells of leaf child */
extern SiftStrCell *sift_f2s_granule_elems(Relation rel, SiftPart *part, uint32 g, const bool *want, int parent, int child,
										   uint32 *n_out);

#endif							/* SIFT_F2_SCOPE_BUILD_INT_H */
