#ifndef SIFT_COL_F2_SCOPE_FFI_H
#define SIFT_COL_F2_SCOPE_FFI_H

#include "postgres.h"
#include "core/store/ops.h"
#include "core/host.h"
#include "utils/rel.h"
#include "core/f2/manifest/manifest.h"
#include "col/scope/ffi.h"
#include "core/memtrack.h"
#include "core/spool.h"
#include "col/f2/meta.h"
#include "col/f2/cube/meta.h"
#include "access/relscan.h"
#include "col/f2/cube/list_cube.h"
#include "col/col.h"
#include "storage/fileset.h"
#include "storage/sharedfileset.h"
#include "storage/relfilelocator.h"
#include "utils/snapshot.h"
#include "core/ffi.h"
#include "col/f2/f2.h"

struct ExplainState;

typedef struct SiftXsCache
{
	uint64		hit;
	uint64		miss;
} SiftXsCache;

typedef struct SiftScopeExecStats
{
	uint64		years, months, dayblocks;
	SiftDeltaStats delta;
	const char *fallback;
	uint64		slice_fallbacks;
	const char *slice_why;		/* the first reason a window was sliced from the rows instead of the stored cubes */
	const char *range_why;		/* the first reason the cubes of years, months and day blocks could not serve a range */
	uint64		l1_mask_scans, l1_mask_granules;
	uint64		pd_memo, pd_hash, pd_granule;	/* pending delete addresses placed in a granule: by the memo of the part, the address hash, the addresses of each granule a read visits */
	uint64		added_rows, added_parts, added_slabs;
	uint64		gone_rows, gone_grans, dv_rows_decoded;
	SiftXsCache dv_delta, slab, gone, hot_sub, live_cube;
	const char *bypass;			/* the first reason a cache was not asked */
} SiftScopeExecStats;

extern bool sift_scope_xs_on;
extern SiftScopeExecStats sift_scope_xs;

/* read(arg) counted into *into (the rescans of a node add up; NULL: not counted). A read nested in another counts apart, and the counters of the outer read come back however the inner one ends */
extern void sift_scope_xs_count(SiftScopeExecStats *into, void (*read) (void *), void *arg);
/* The two lines of EXPLAIN (ANALYZE, SIFT): Scope Summary Work and Scope Caches */
extern void sift_scope_xs_explain(const SiftScopeExecStats *xs, struct ExplainState *es);

#define SIFT_SCOPE_SPILL_BLK (64 * 1024)
#define SIFT_SCOPE_SPILL_SLOTS 32
#define SIFT_SCOPE_SPILL_SLOTS_DEFAULT 2
#define SIFT_SCOPE_SPILL_PAGE 64

typedef struct SiftScopeSpill
{
	BufFile    *file;
	MemoryContext mcxt;
	const char *name;
	uint32		blk;			/* the raw bytes of a block */
	uint32		nslots;			/* the blocks it keeps decompressed, at most SIFT_SCOPE_SPILL_SLOTS */
	uint64		raw_len;
	uint64		disk_len;
	char	   *prefix;
	uint64		prefix_cap;
	bool		owns_prefix;
	uint32		nblks;
	uint32		first;
	uint32		count;
	uint64		blk_off[SIFT_SCOPE_SPILL_PAGE + 1];
	uint8		blk_lz4[SIFT_SCOPE_SPILL_PAGE];
	BufFile    *offsets;
	BufFile    *flags;
	bool		dir_seek;
	uint64		refills;
	char	   *wbuf;
	uint32		wlen;
	bool		need_seek;
	char	   *rbuf[SIFT_SCOPE_SPILL_SLOTS];
	uint32		rblk[SIFT_SCOPE_SPILL_SLOTS];
	uint64		rlru[SIFT_SCOPE_SPILL_SLOTS];
	uint64		lru_clock;
	uint64		blks_decompressed;
	uint64		bytes_decompressed;
} SiftScopeSpill;

typedef SiftScopeSpill SiftLz4Writer;
typedef SiftScopeSpill SiftLz4Reader;

extern void sift_f2s_bridge_finish(int slot, bool committed);

/* Keep the retired extents until the active summaries no longer name any input of the bridge. */
extern bool sift_f2s_bridge_fence(Relation rel, BlockNumber start, uint32 nblocks, FullTransactionId release);
extern bool sift_f2s_bridge_needed(Relation rel);

/* Active concurrent CREATE INDEX / REINDEX lineage consumer registry. */

struct SiftPendDelIndex;

typedef struct SiftBridgeUnnamed
{
	SiftPartDesc desc;
	uint64		part_id;
	const struct SiftPendDelIndex *dead;
} SiftBridgeUnnamed;

typedef struct SiftF2MemberRow
{
	int64		id;
	uint32		group;
	uint32		weight;
} SiftF2MemberRow;

typedef struct SiftF2MemberRead
{
	SiftMemTracker mem;
	SiftScopeMembers *out;
	const int64 *keys;
	uint32		nkeys;
	SiftSpool  *rows;
	SiftF2MemberRow last;
	uint32		total;
	uint32		limit;
	SiftKeyMap *map;
	bool		by_key;
	int64		key;
} SiftF2MemberRead;

extern void sift_f2s_read_members(SiftF2MemberRead *r, Relation heap, Relation index, const SiftScopeSpec *spec, Snapshot snap, SiftKeyMap *km);

typedef struct SiftScopeStorage
{
	Relation	base;
	Relation	summaries;
	uint64		summary_gen;
	struct SiftDerivedBuild *build;
	uint64		publication_cost;
} SiftScopeStorage;

struct SiftF2ScopeCfg;
struct SiftF2Store;

typedef struct SiftScopeOptions
{
	AttrNumber	member;
	AttrNumber	time;
	const char *dims;
	const char *measures;
	int			topk;
	const char *ring_cols;
	List	   *predicate;
	const SiftScopeSpec *spec;
} SiftScopeOptions;

extern bool sift_scope_storage_open(const SiftScopeStorage *storage, int ord, SiftScopeMeta *meta, uint32 flags);

extern Relation sift_scope_am_owner(const SiftScopeStorage *storage);
extern void sift_scope_am_options(Relation index, SiftScopeOptions *options);
extern bool sift_scope_am_ref(const SiftScopeStorage *storage, SiftManifestScopeRef *ref);
extern bool sift_scope_am_current(Relation base, Relation summary, const SiftScopeMeta *meta);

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
 * The router of a scan that keeps the rows of some members of a scope (an IN list of its member column among preds: ascending codes of an integer member, NULLs no member): the granules the summary
 * names for the keys of the members, and for a member of no key those whose member zone holds it; NULL when no scope of rel routes such a list (no summary, no pairs kept with it, a column delta on
 * its leaves) or the members take more than 60% of the granules. A part the summary does not name and every slab are read whole.
 */
extern SiftScopeRouter *sift_f2_scope_member_router(Relation rel, Snapshot snap, const SiftColPred *preds, int npreds, MemoryContext mcxt);

extern uint32 sift_scope_router_nparts(const SiftScopeRouter *r);
extern bool sift_scope_router_equal(const SiftScopeRouter *a, const SiftScopeRouter *b);
extern const SiftScopeRouter *sift_scope_router_intersect(const SiftScopeRouter *a, const SiftScopeRouter *b, MemoryContext cx);

/* The scan reads only the granules of the router (it must outlive the scan; NULL: every one); call it after the rescan */
extern void sift_f2_scan_set_scope_router(IndexScanDesc scan, const SiftScopeRouter *router);

#ifdef SIFT_TESTING
extern void sift_f2s_pair_fold(const SiftScopePairMap *pm, bool begin);
#endif

/* What a participant wrote, in the shared memory of the build */
typedef struct SiftHandoffLen
{
	uint64		shm_len;
	uint64		raw_len;
	uint64		disk_len;
} SiftHandoffLen;

typedef struct SiftHandoffWriter
{
	char	   *shm;
	uint64		cap;
	uint64		shm_len;
	uint64		raw_len;
	SharedFileSet *fs;
	const char *name;
	MemoryContext mcxt;		/* the participant's: the file and its writer are made on the first byte past the slot, under any caller */
	BufFile    *file;
	SiftLz4Writer lz4;
	SiftScopePoolBudget *budget;
	uint64		budget_held;
} SiftHandoffWriter;

typedef struct SiftHandoffReader
{
	const char *shm;
	BufFile    *file;
	SiftLz4Reader lz4;
#ifdef SIFT_TESTING
	char		name[64];
#endif
} SiftHandoffReader;

extern void sift_handoff_write(void *arg, const void *bytes, uint64 len);
/* The tail compressed and its file closed: what a reader needs */
extern SiftHandoffLen sift_handoff_finish(SiftHandoffWriter *w);

extern void sift_handoff_reader_open(SiftHandoffReader *r, char *shm, SiftHandoffLen len, SharedFileSet *fs, const char *name);
extern void sift_handoff_read(void *arg, uint64 off, uint64 len, void *dst);

#define SIFT_SCOPE_DUE_MAX_ROWS		2000000U

typedef enum SiftScopeDue
{
	SIFT_SCOPE_FRESH,
	SIFT_SCOPE_DUE,
	SIFT_SCOPE_URGENT
} SiftScopeDue;

static inline SiftScopeDue
sift_scope_refresh_tier(uint32 retired, uint32 bridged, uint32 pair_edits,
						uint64 added, uint64 kept, uint64 overlay_rows)
{
	if (retired > bridged || pair_edits > SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS ||
		(added > 0 && added >= (overlay_rows * 4 + 4) / 5))
		return SIFT_SCOPE_URGENT;
	if (pair_edits >= SIFT_SCOPE_DUE_PAIR_EDITS || retired > 1 ||
		(added > 0 && added >= Min(SIFT_SCOPE_DUE_MAX_ROWS, (kept + added + 49) / 50)))
		return SIFT_SCOPE_DUE;
	return SIFT_SCOPE_FRESH;
}

static inline bool
sift_scope_rebuild_cost(uint64 dirty_granules, uint64 live_granules, uint32 dirty_chunks, uint32 chunks)
{
	return chunks > 0 && 4 * dirty_granules > 3 * live_granules && 4 * dirty_chunks >= 3 * chunks;
}

typedef struct SiftScopeReconcileCost
{
	uint64		changed_members;
	uint64		total_members;
	uint64		ckpt_pairs;
	uint64		live_pairs;
	uint64		live_rows;
	uint64		steps;
	uint64		rebuild_steps;
	bool		resume_diff;
} SiftScopeReconcileCost;

/*
 * Choose between multi-step ranged reconcile and a full rebuild by computed cost.
 *
 * Every term is in record units (fact rows and pair entries), weighted by the
 * maintenance-step reader fallback window (steps vs rebuild_steps):
 * - Full rebuild: scans live_rows once and builds + writes live_pairs once.
 * - Ranged reconcile over steps > 1: refolds the changed_members share of
 *   live_rows, writes the checkpoint on each step, and on the remaining
 *   (steps - 1) steps rebuilds the live pair map and re-diffs the checkpoint
 *   (averaging half the checkpoint when resuming past the reconciled range,
 *   else the full checkpoint).
 */
static inline bool
sift_scope_reconcile_should_rebuild(const SiftScopeReconcileCost *c)
{
	const uint64 steps = Max(c->steps, (uint64) 1);
	const uint64 rebuild_steps = Max(c->rebuild_steps, (uint64) 1);
	const uint64 total_members = Max(c->total_members, Max(c->changed_members, (uint64) 1));
	const uint64 rem = steps - 1;
	unsigned __int128 reconcile_fact;
	unsigned __int128 diff_pairs;
	unsigned __int128 scan_cost;
	unsigned __int128 rediff_cost;
	unsigned __int128 ckpt_write_cost;
	unsigned __int128 reconcile_work;
	unsigned __int128 rebuild_work;

	if (steps <= 1)
		return false;
	reconcile_fact = ((unsigned __int128) c->live_rows * c->changed_members + total_members - 1) / total_members;
	diff_pairs = (unsigned __int128) c->ckpt_pairs + c->live_pairs;
	scan_cost = c->resume_diff ? (rem * diff_pairs + 1) / 2 : rem * diff_pairs;
	rediff_cost = (unsigned __int128) rem * c->live_pairs + scan_cost;
	ckpt_write_cost = (unsigned __int128) rem * ((diff_pairs + 1) / 2) + c->live_pairs;
	reconcile_work = reconcile_fact + rediff_cost + ckpt_write_cost;
	rebuild_work = (unsigned __int128) c->live_rows + (unsigned __int128) 2 * c->live_pairs;
	return reconcile_work * steps > rebuild_work * rebuild_steps;
}

/* MVCC-safe per-dirty-part DV mini-delta cache (compact dead rows decoded once per dirty part) */
typedef struct SiftDvDeltaKey
{
	RelFileLocator locator;
	RelFileLocator summary;
	uint32		relhash;
	bool		has_relhash;
	uint64		part_gen;
	uint64		dv_gen;
	uint64		dv_lsn;
	uint64		dv_count;
	uint32		dv_pages;
	int			ord;
	uint64		meta_gen;
	int			excl_key;
	SiftScopeNeedMask need;
} SiftDvDeltaKey;

#define SIFT_DELTA_COLUMNS \
	uint32		nrows; \
	uint32		nselected; \
	uint64	   *selected; \
	uint16		nmeas; \
	uint16		ndims; \
	bool		has_time; \
	int64	   *member; \
	int64	   *time; \
	uint8	   *time_null; \
	int64	   *dim[SIFT_SCOPE_DIMS_CAP]; \
	int64	   *meas[SIFT_SCOPE_MEAS_CAP]; \
	uint8	   *meas_null[SIFT_SCOPE_MEAS_CAP]

typedef struct SiftDvDeltaEntry
{
	SIFT_DELTA_COLUMNS;
} SiftDvDeltaEntry;

/* MVCC-safe per-L0-slab live-row + extra-ring mini-delta cache */
typedef struct SiftSlabCacheKey
{
	RelFileLocator locator;
	RelFileLocator summary;
	uint32		relhash;
	bool		has_relhash;
	uint64		part_id;
	uint64		part_gen;
	uint64		dv_gen;
	uint64		dv_lsn;
	uint64		dv_count;
	uint32		dv_pages;
	int64		scope_key;
	bool		keyed;
	SiftScopeNeedMask need;
	BlockNumber slab_blk;
	uint64		slab_lsn;
	uint64		slab_count;
	uint32		slab_pages;
	BlockNumber pend_del_blk;
	uint64		pd_lsn;
	uint64		pd_count;
	uint32		pd_pages;
	int			ord;
	uint64		meta_gen;
	int			excl_leaf;
} SiftSlabCacheKey;

/* The measure paths, dims and map measures whose slab values carry no variant tags a cube cannot fold */
typedef struct SiftSlabExact
{
	SiftMeasMask path;
	uint32		dim;
	SiftMeasMask map;
} SiftSlabExact;

typedef struct SiftSlabCacheEntry
{
	union
	{
		SiftDvDeltaEntry columns;
		struct
		{
			SIFT_DELTA_COLUMNS;
		};
	};
	uint8		nrings;
	bool		is_href;
	SiftSlabExact exact;
	int64		time_min;
	int64		time_max;
	uint64	   *tid;
	uint32	   *raw_row;
	uint32	   *granule;
	int64	   *ring[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	uint8	   *ring_null[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
} SiftSlabCacheEntry;

#undef SIFT_DELTA_COLUMNS

/* MVCC-safe rebuilt object-live cube cache (for min/max/float/heavy-DV granule rebuilds) */
typedef struct SiftLiveCubeKey
{
	RelFileLocator locator;
	RelFileLocator summary;
	uint32		relhash;
	bool		has_relhash;
	uint64		meta_gen;
	uint64		dv_sig;
	int			ord;
	int			excl_leaf;
	bool		unfiltered_excl;
	bool		distinct;
	int64		scope_key;
	int32		month_id;
	SiftScopeNeedMask need;
} SiftLiveCubeKey;

extern void sift_scope_hot_cache_forget(const RelFileLocator *locator);

struct SiftScopeMembers;

/* The scopes the relation declares, and whether it declares any */
extern int	sift_f2_nscopes(Relation rel);
/* The members of the pairs of scope ord of the index for the scope keys, as the snapshot sees them: values of the member column's type (member_type), with how many of the keys each has. keys
 * (ascending, distinct) are codes of km, the map the reader coded them with (NULL for an integer key): the codes of a key no store holds are the map's own */
extern void sift_f2s_key_members(Relation heap, Relation index, Relation summary, int ord, Snapshot snap, SiftKeyMap *km, const int64 *keys, uint32 nkeys, Oid member_type, bool by_key, struct SiftScopeMembers *out);
extern bool sift_f2_scoped(Relation rel);

/*
 * The summaries an index build writes with its parts (build_fused.c): begun by the leader before the parallel mode of the build (the pairs, NULL when a scope is built after the
 * parts), decided from the rows of the first phase before the parts are written (each scope those rows cannot decide is left to be built after them; false: every one is), placed in shared
 * memory for the participants of a parallel build, fed each part a participant wrote, and finished by the leader once the parts are in the manifest: the scopes whose decisions the parts
 * confirm published under flags, a bit each by ordinal; the others are built after the parts (sift_f2_scope_build, sift_f2_scope_prebuild).
 */
typedef struct SiftF2ScopeFuse SiftF2ScopeFuse;
struct SiftBuildSharedCodecs;
struct FileSet;
extern SiftF2ScopeFuse *sift_f2_scope_fuse_begin(Relation heap, Relation index, int nranges, int max_participants);
extern bool sift_f2_scope_fuse_decide(SiftF2ScopeFuse *fz, const struct SiftBuildSharedCodecs *codecs, int nparticipants);
extern void sift_f2_scope_fuse_share(SiftF2ScopeFuse *fz, void *at, struct FileSet *fs, struct ParallelContext *pcxt);
extern SiftF2ScopeFuse *sift_f2_scope_fuse_attach(Relation heap, Relation index, void *at, struct FileSet *fs, int who);
extern void sift_f2_scope_fuse_part(SiftF2ScopeFuse *fz, int range, uint64 part_id, const SiftPartDesc *d);
extern void sift_f2_scope_fuse_flush(SiftF2ScopeFuse *fz);
extern uint32 sift_f2_scope_fuse_finish(SiftF2ScopeFuse *fz, uint8 flags);
extern void sift_f2_scope_fuse_end(SiftF2ScopeFuse *fz);
/* sift_f2_scope_fuse_end in a PG_CATCH after sift_error_take (core/ffi.h): the files are closed quietly */
extern void sift_f2_scope_fuse_abort(SiftF2ScopeFuse *fz);

/*
 * The summaries of the scopes of the relation a summary can be made of (an integer member) but those of done (a bit each by ordinal, as sift_f2_scope_fuse_finish gives them), built
 * over the entity parts of the manifest as it is, replace the ones the directory names, in one commit; heap: the table of the index, rel for a table
 */
extern void sift_f2_scope_build(Relation heap, Relation rel, uint32 done);
/* The first pass of a concurrent build: the summaries are written as SIFT_SCOPEREF_PREBUILT, which no read opens */
extern void sift_f2_scope_prebuild(Relation heap, Relation rel, uint32 done);
/* Does a scope of rel a summary can be made of remain to be built after those of done */
extern bool sift_f2_scope_pending(Relation rel, uint32 done);
/* True when at least one scope of rel can be patched/flipped in CIC Phase 2 (not unconditionally rejected by patchable()) */
extern bool sift_f2_scope_prebuildable(Relation rel);
/* The validation pass: each prebuilt summary flipped in-place or patched with what changed since (sift_spm_diff) and published active; true if any old summary extents were replaced */
extern bool sift_f2_scope_validate(Relation heap, Relation rel);
/* A refresh asked of the maintenance queue when a summary is due (P2) or urgent (P1); false when the queue is not there */
extern bool sift_f2_scope_request_refresh(Relation rel);

/* A compaction names the summaries again in its own commit: for the edit e (part_id, drop_gens, add_parts and the rest set), the summaries that name a part it drops are refreshed against the parts the commit leaves, and e gets them as update_scopes and the extents of the ones they replace in release; call it before sift_manifest_commit(rel, e), with the partition locked. A summary that needs no refresh, or cannot be built now, is left as it is */

/* The summary of scope ord written again as it is into the extents sift_part_prefer_extents holds, the blocks it was in released: the move of the part that holds the end of the file */
extern void sift_f2_scope_move(Relation rel, int ord);
/* Move the stream blocks of scope ord at or above cut into to[0..nto) and rewrite its header/extlist; returns false and releases new blocks if the scope changed concurrently */
extern bool sift_f2_scope_move_tail(Relation rel, int ord, uint64 gen, BlockNumber header, BlockNumber cut, const SiftExtent *to, int nto);
extern bool sift_f2_scope_move_chunk(Relation rel, int ord, uint32 slot, uint64 gen, BlockNumber header, BlockNumber cut,
									 const SiftExtent *to, int nto, const SiftExtent *root_to, int nroot_to);

/* The blocks of the summary of scope ord (the extents of its part), and the rows of its part header: false when the scope has none */
extern SiftExtent *sift_scope_part_blocks(Relation rel, const SiftPart *part, const SiftPart *keep, bool owned_only, int *n);

/* The packed summary and the reader of its stored part */
extern bool sift_f2_scope_open_part(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags);
#ifdef SIFT_TESTING
extern bool sift_test_absorb_live_row;
#endif

/* An opened summary: the object, the entity parts it describes and the entity side the queries over it read (deletion vectors, strides, cubes of whole granules) */
typedef struct SiftF2Scope SiftF2Scope;

struct SiftF2Scope
{
	const bool *patched_leaves;
	Relation    summary;
	Relation	rel;
	MemoryContext cx;
	int			ord;
	SiftScopeMeta meta;
	int64	   *changed;		/* the members whose pairs changed since the summary for the keys the read asked for, ascending, each a member the keys may have gained or lost (f2_scope_delta.c) */
	uint32		nchanged;
	SiftScopeEntity entity;
	SiftScopeGranSource source;	/* the zones and rows of the granules of the entity parts, for a read that looks for the granules of some members */
	Snapshot	snap;
	uint64		max_part_gen;
	Relation	heap;			/* the table of the index, rel itself for a table */
	int			member_leaf;	/* the leaf of the member of the pairs */
	int			dset_filter_meas;	/* -1: none, else measure slot filtering dset[1] */
	int			nrings;			/* the rings of the summary: its time leaf and the order leaves; ring_col[q] is the column of ring q */
	int			ring_col[SIFT_SCOPE_TOPK_RINGS_CAP];
};

/*
 * NULL when the scope has no summary yet; an ERROR when the parts it describes are gone (the refresh has not run). excl_col (a column of the relation, 0 for none) is a leaf of the query whose non-NULL
 * rows it leaves out (`WHERE deleted_at IS NULL`): the entity side counts them with the rows of the deletion vectors, so that the cubes read less them (sift_f2_scope_excl_ok).
 */
extern SiftKeyMap *sift_f2_scope_plan_keymap(Relation rel, Oid summary_oid, int ord);
extern SiftF2Scope *sift_f2_scope_open_plan(Relation rel, Oid summary_oid, uint64 summary_gen, int ord, Snapshot snap, int excl_col, const int64 *keys,
											uint32 nkeys, SiftKeyMap *km, SiftMeasMask measures, uint32 dim_mask, const List *maps, SiftScopeSpan span,
											bool distinct, bool complete_maps, bool dim_bins);
extern SiftF2Scope *sift_f2_scope_open_storage(const SiftScopeStorage *storage, int ord, Snapshot snap, int excl_col, const int64 *keys,
											uint32 nkeys, SiftKeyMap *km, SiftMeasMask measures, uint32 dim_mask, const List *maps, SiftScopeSpan span,
											bool distinct, bool complete_maps, bool dim_bins);
extern SiftScopeNeedMask sift_f2_scope_need(const SiftF2Scope *sc);

/* The ring (0: the time leaf) of an opened summary whose order leaf is the column col, -1 when it has none */
extern int	sift_f2_scope_ring_of(const SiftF2Scope *sc, int col);
/* Can the column be the order of a ring (a timestamp, a date or an integer), and can its NULLs be told from its values for a query that keeps the NULL rows of scope ord */
extern bool sift_f2_scope_ring_eligible(Relation rel, int col);
extern bool sift_f2_scope_excl_ok(Relation rel, int ord, int col);

/* One value of a leaf of a row: what the leaf holds (INT: i, F4 and F8: f, STR: s and len), isnull, and the tag of a value it could not hold (a NULL cell with a tag is not NULL, the heap has the value) */
typedef struct SiftF2ScopeCell
{
	int64		i;
	double		f;
	const char *s;
	uint32		len;
	bool		isnull;
	uint8		tag;
} SiftF2ScopeCell;

/* A row the summary lacks (of a slab, or of a part it does not name) that the snapshot sees: its time leaf and where its cells are */
typedef struct SiftF2ScopeAdded
{
	int64		time;
	uint32		src;
	uint32		g;
	uint32		row;
} SiftF2ScopeAdded;

/*
 * Test-only telemetry of the summaries this backend builds and refreshes (scope/stats_test.c): SIFT_SCOPE_BUILD_STATS is where a serial build or a refresh leaves its counters, which
 * SIFT_SCOPE_NOTE adds to the totals under the name of what ran; NULL and nothing in a release build
 */
#ifdef SIFT_TESTING
extern void sift_f2_scope_note_qual(void);
extern void sift_f2_scope_note(const char *mode, bool built);
extern void sift_f2_scope_note_validated(void);
extern void sift_f2_scope_note_map_sort_put(void);
#define SIFT_SCOPE_NOTE_VALIDATED() sift_f2_scope_note_validated()
#define SIFT_SCOPE_NOTE_MAP_SORT_PUT() sift_f2_scope_note_map_sort_put()
#else
#define SIFT_SCOPE_NOTE_VALIDATED() ((void) 0)
#define SIFT_SCOPE_NOTE_MAP_SORT_PUT() ((void) 0)
#endif
extern void sift_f2_scope_close(SiftF2Scope *sc);
/* The rings of a summary the cache lent are readable: a statement that reads cubes only never unpacks them; false when the section is damaged */
extern bool sift_f2_scope_rings(SiftF2Scope *sc);

/* The summary describes the entity parts of the manifest and the pairs as they are, and the schema of the leaves: false after a compaction, a part written since, an edit of the pairs or of the table */
extern bool sift_f2_scope_current(Relation rel, int ord);
/* The same for an inspection, which never waits: false, with *current unset, while another session holds a lock that conflicts with a read of the tables the scope reads */
extern bool sift_f2_scope_current_nowait(Relation rel, int ord, bool *current);

#include "core/store/ops.h"

/* The columns of the relation (1-based attributes) a summary is made of: the member, the time (0: none) and the measures of its cubes in the order the cubes keep them; false when the scope is not summarized */
typedef struct SiftF2ScopeLayout
{
	uint64		summary_gen;
	Bitmapset  *ring_cols;
	int         topk;
	int			member_col;
	int			time_col;
	bool		has_entity_month;
	bool		has_em_day_masks;
	bool		has_dsets;
	int			nmeas;
	int			meas_col[SIFT_SCOPE_MEAS_CAP];
	int			meas_path[SIFT_SCOPE_MEAS_CAP];
	char		meas_key[SIFT_SCOPE_MEAS_CAP][64];
	SiftMeasMask float_meas;
	SiftMeasMask bin_meas;
	SiftMeasMask complete_map_meas;
	double		bin_cut[SIFT_SCOPE_MEAS_CAP][2];
	uint8		meas_scale[SIFT_SCOPE_MEAS_CAP];	/* a numeric measure: the digits after the point of its scaled integer */
	int			ndims;
	SiftScopeLayoutDim dims[SIFT_SCOPE_LAYOUT_DIMS];
	int			nrollups;
	SiftScopeLayoutRollup rollups[SIFT_SCOPE_LAYOUT_ROLLUPS];
	uint8		nlist_cubes;
	SiftScopeLayoutListCube list_cubes[SIFT_SCOPE_LAYOUT_LIST_CUBES];
} SiftF2ScopeLayout;

#endif	/* SIFT_COL_F2_SCOPE_FFI_H */
