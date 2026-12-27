#ifndef SIFT_COL_F2_SCOPE_FFI_H
#define SIFT_COL_F2_SCOPE_FFI_H

#include "postgres.h"
#include "core/store/delta.h"
#include "core/host.h"
#include "utils/rel.h"
#include "core/f2/manifest/manifest.h"
#include "col/scope/scope.h"
#include "core/memtrack.h"
#include "core/spool.h"
#include "core/store/ops.h"
#include "col/f2/cache.h"
#include "col/f2/cube/meta.h"
#include "access/relscan.h"
#include "col/f2/cube/mask.h"
#include "col/col.h"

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

#endif
