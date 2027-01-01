#ifndef SIFT_COL_SCOPE_INT_H
#define SIFT_COL_SCOPE_INT_H
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_f2_scope_host_pg_testing[])(void);
#include "postgres.h"
#include "core/store/ops.h"
#include "core/host.h"
#include "utils/rel.h"
#include "core/f2/meta.h"
#include "col/pg.h"
#include "core/cachebudget.h"
#include "core/sift.h"
#include "col/f2/meta.h"
#include "col/f2/del/pend.h"
#include "access/relscan.h"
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
extern void sift_scope_xs_count(SiftScopeExecStats *into, void (*read) (void *), void *arg);
extern void sift_scope_xs_explain(const SiftScopeExecStats *xs, struct ExplainState *es);
#define SIFT_SCOPE_SPILL_BLK (64 * 1024)
typedef struct SiftScopeSpill
{
	BufFile    *file;
	uint64		rust[171];
} SiftScopeSpill;
extern void sift_f2s_bridge_finish(int slot, bool committed);
extern bool sift_f2s_bridge_fence(Relation rel, BlockNumber start, uint32 nblocks, FullTransactionId release);
extern bool sift_f2s_bridge_needed(Relation rel);
struct SiftPendDelIndex;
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
typedef struct SiftScopeRouter SiftScopeRouter;
extern SiftScopeRouter *sift_f2_scope_member_router(Relation rel, Snapshot snap, const SiftColPred *preds, int npreds, MemoryContext mcxt);
extern void sift_f2_scan_set_scope_router(IndexScanDesc scan, const SiftScopeRouter *router);
#ifdef SIFT_TESTING
#define sift_f2s_pair_fold ((void (*)(const SiftScopePairMap *pm, bool begin)) sift_vtbl_f2_scope_host_pg_testing[0])
#endif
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
	SiftScopeSpill lz4;
	SiftScopePoolBudget *budget;
	uint64		budget_held;
} SiftHandoffWriter;
typedef struct SiftHandoffReader
{
	const char *shm;
	BufFile    *file;
	SiftScopeSpill lz4;
#ifdef SIFT_TESTING
	char		name[64];
#endif
} SiftHandoffReader;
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
#undef SIFT_DELTA_COLUMNS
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
#define sift_scope_hot_cache_forget ((void (*)(const RelFileLocator *locator)) sift_vtbl_f2_scope_host_pg[127])
struct SiftScopeMembers;
extern void sift_f2s_key_members(Relation heap, Relation index, Relation summary, int ord, Snapshot snap, SiftKeyMap *km, const int64 *keys, uint32 nkeys, Oid member_type, bool by_key, struct SiftScopeMembers *out);
extern bool sift_f2_scoped(Relation rel);
typedef struct SiftF2ScopeFuse SiftF2ScopeFuse;
struct SiftBuildSharedCodecs;
struct FileSet;
extern SiftF2ScopeFuse *sift_f2_scope_fuse_begin(Relation heap, Relation index, int nranges, int max_participants);
extern bool sift_f2_scope_fuse_decide(SiftF2ScopeFuse *fz, const struct SiftBuildSharedCodecs *codecs, int nparticipants);
#define sift_f2_scope_fuse_share ((void (*)(SiftF2ScopeFuse *fz, void *at, struct FileSet *fs, struct ParallelContext *pcxt)) sift_vtbl_f2_scope_host_pg[24])
extern SiftF2ScopeFuse *sift_f2_scope_fuse_attach(Relation heap, Relation index, void *at, struct FileSet *fs, int who);
extern void sift_f2_scope_fuse_part(SiftF2ScopeFuse *fz, int range, uint64 part_id, const SiftPartDesc *d);
extern void sift_f2_scope_fuse_flush(SiftF2ScopeFuse *fz);
extern uint32 sift_f2_scope_fuse_finish(SiftF2ScopeFuse *fz, uint8 flags);
extern void sift_f2_scope_fuse_end(SiftF2ScopeFuse *fz);
extern void sift_f2_scope_fuse_abort(SiftF2ScopeFuse *fz);
extern void sift_f2_scope_build(Relation heap, Relation rel, uint32 done);
extern void sift_f2_scope_prebuild(Relation heap, Relation rel, uint32 done);
extern bool sift_f2_scope_pending(Relation rel, uint32 done);
#define sift_f2_scope_prebuildable ((bool (*)(Relation rel)) sift_vtbl_f2_scope_host_pg[26])
extern bool sift_f2_scope_validate(Relation heap, Relation rel);
#define sift_f2_scope_request_refresh ((bool (*)(Relation rel)) sift_vtbl_f2_scope_host_pg[27])
extern void sift_f2_scope_move(Relation rel, int ord);
extern bool sift_f2_scope_move_tail(Relation rel, int ord, uint64 gen, BlockNumber header, BlockNumber cut, const SiftExtent *to, int nto);
extern bool sift_f2_scope_move_chunk(Relation rel, int ord, uint32 slot, uint64 gen, BlockNumber header, BlockNumber cut, const SiftExtent *to, int nto, const SiftExtent *root_to, int nroot_to);
#define sift_scope_part_blocks ((SiftExtent *(*)(Relation rel, const SiftPart *part, const SiftPart *keep, bool owned_only, int *n)) sift_vtbl_f2_scope_host_pg[129])
extern bool sift_f2_scope_open_part(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags);
#ifdef SIFT_TESTING
extern bool sift_test_absorb_live_row;
#endif
typedef struct SiftF2Scope SiftF2Scope;
extern SiftKeyMap *sift_f2_scope_plan_keymap(Relation rel, Oid summary_oid, int ord);
extern bool sift_f2_scope_excl_ok(Relation rel, int ord, int col);
typedef struct SiftF2ScopeCell
{
	int64		i;
	double		f;
	const char *s;
	uint32		len;
	bool		isnull;
	uint8		tag;
} SiftF2ScopeCell;
#ifdef SIFT_TESTING
#define sift_f2_scope_note_qual ((void (*)(void)) sift_vtbl_f2_scope_host_pg_testing[7])
extern void sift_f2_scope_note(const char *mode, bool built);
#define sift_f2_scope_note_validated ((void (*)(void)) sift_vtbl_f2_scope_host_pg_testing[8])
#define sift_f2_scope_note_map_sort_put ((void (*)(void)) sift_vtbl_f2_scope_host_pg_testing[6])
#define SIFT_SCOPE_NOTE_VALIDATED() sift_f2_scope_note_validated()
#define SIFT_SCOPE_NOTE_MAP_SORT_PUT() sift_f2_scope_note_map_sort_put()
#else
#define SIFT_SCOPE_NOTE_VALIDATED() ((void) 0)
#define SIFT_SCOPE_NOTE_MAP_SORT_PUT() ((void) 0)
#endif
extern bool sift_f2_scope_current(Relation rel, int ord);
extern bool sift_f2_scope_current_nowait(Relation rel, int ord, bool *current);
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
#include <math.h>
#include "storage/buffile.h"
extern void sift_scube_widen(SiftScopeCubeAcc *a, const SiftScopeShape *to);
#define SIFT_SCOPE_POOL_INLINE	(16 * 1024 * 1024)
typedef struct SiftScopePoolRef SiftScopePoolRef;
typedef struct SiftScopePool
{
	MemoryContext mcxt;
	StringInfoData bytes;
	uint64		len;
	uint64		limit;
	uint64		owned_len;
	SiftScopePoolBudget *shared;
	uint64		shared_held;
	const void *borrow_source;
	SiftScopePoolRef *refs;
	uint32		nrefs;
	uint32		cap_refs;
	SiftScopeSpill spill;
} SiftScopePool;
typedef struct SiftScopeSort
{
	SiftScopePool pool[2];
	MemoryContext cx;
	SiftScopePoolBudget *budget;
	int			(*cmp) (const void *, const void *);
	char	   *items;
	uint32		size;
	uint32		cap;
	uint32		max_cap;
	uint32		n;
	uint32		runs;
	uint32		active;
	bool		unique;
} SiftScopeSort;
typedef struct SiftScopePartSource
{
	uint32		nparts;
	uint32		granules;
	uint64		max_gen;
	uint64		active_gen;
	uint64		active_part_id;
	bool		multi_part_ids;
	const void *parts[2];
	bool		has_owners;
} SiftScopePartSource;
typedef struct SiftScopeDict SiftScopeDict;
typedef struct SiftCubeKeyPlan SiftCubeKeyPlan;
typedef struct SiftRefreshJob
{
	const SiftScopeMeta *old;
	SiftScopeBuildSpec spec;
	SiftScopePairMap *sub;		/* the pairs of the keys of plans that have any */
	const SiftScopePairMap *pairs;
	SiftCubeKeyPlan *plans;			/* ascending by key */
	uint32		nplans;
	SiftScopePartMapEntry *parts;	/* the part map of the result: retired parts have part_gen 0, new parts follow */
	uint64	   *part_ids;		/* base partition id per part when old is partition-aligned (NULL on legacy) */
	uint32	   *part_phys_first;	/* physical_first per part when old is v3 (NULL when all 0) */
	uint32	   *base_order;		/* the indexes of parts ascending by base granule (set by sift_refresh_run) */
	uint32		nparts;
	uint32		total_granules;
	uint64		max_part_gen;
	uint32		all_lo;			/* the granules every key of plans takes in the rebuild, besides its own mask: [all_lo, all_hi) */
	uint32		all_hi;
	const uint32 *pass;			/* ascending: the granules the rebuild passes over */
	uint32		npass;
	const uint64 *retired_gens;
	uint32		nretired_gens;
	int64	   *changed;		/* ascending: the members whose pairs the refresh changes */
	uint32		nchanged;
	uint64	   *dirty_part_ids;	/* sorted unique base partition ids being rebuilt (NULL on legacy) */
	uint32		ndirty_part_ids;
	uint64		sub_granules;
	uint32		new_l0_slices;	/* new L0 slices allocated by in-place membership patches, starting at old->hdr.nl0_slices */
	SiftScopePool kept;			/* the kept tables of plans, charged to the pool budget of spec and spilled past it */
#ifdef SIFT_TESTING
	uint64		exact_posting_hit_granules, granules_after_part_expand, granules_after_key_expand, em_repair_rows;
#endif
} SiftRefreshJob;
struct SiftOptWriters;
struct SiftScopeDict;
extern bool sift_test_scope_force_dense;
#ifdef SIFT_TESTING
typedef struct SiftScopeProjEmTestStats
{
	int64		non_member_payload_decodes;
	int64		member_first_skips;
	int64		em_post_sparse_cube_reads;
	int64		em_sparse_drops;
	int64		em_slot_cache_hits;
} SiftScopeProjEmTestStats;
extern SiftScopeProjEmTestStats sift_f2_scope_proj_em_stats;
#endif
#define SIFT_EM_MIN_BUDGET ((Size) (64 * 1024))
#ifdef SIFT_TESTING
static inline void
sift_scope_internal_rebuild(SiftScopeBuildStats *stats, const char *reason)
{
	if (stats)
	{
		stats->internal_full_rebuilds++;
		stats->internal_rebuild_reason = reason;
	}
}
#endif
typedef struct EmKey
{
	int64		entity_id;
	uint64		part_id;
	int32		month_id;
	uint8		is_excl;
} EmKey;
typedef struct EmSlotHdr
{
	EmKey		k;
	uint64		row_count;
	int64		time_min, time_max;
	uint32		time_nn, time_min_cnt, time_max_cnt;
	SiftMeasMask skip_mask;
	SiftMeasMask bin_mask;
	uint32		day_mask;
	uint32		dim_slot : 30;
	uint32		has_time : 1;
	uint32		day_unknown : 1;
	uint32		pad_dm;
} EmSlotHdr;
StaticAssertDecl(sizeof(EmSlotHdr) % 8 == 0, "EmSlotHdr 8-byte aligned");
typedef struct SiftPairRun SiftPairRun;
typedef struct SiftPairIter
{
	bool		(*next) (void *arg, SiftPairRun *out);
	void		(*close) (void *arg);
	void	   *arg;
} SiftPairIter;
static inline void
sift_pair_iter_close(SiftPairIter *it)
{
	if (it != NULL)
		it->close(it->arg);
}
struct SiftScopePool;
struct StringInfoData;
typedef struct SiftScopeMemberSpan
{
	int64		id;
	uint64		first;
	uint64		end;
} SiftScopeMemberSpan;
struct SiftScopePairProbe
{
	void	   *arg;
#ifdef SIFT_TESTING
	uint64		lookups;
	bool		quiet;
#endif
	uint32		(*lower_bound) (void *arg, int64 member);
	SiftScopeMemberSpan (*member_at) (void *arg, uint32 pos);
	int64		(*key_at) (void *arg, uint32 pos);
	uint32		(*ordinal_at) (void *arg, uint64 pos);
	void		(*close) (void *arg);
	bool		(*lookup_member) (void *arg, int64 member, uint64 *first, uint64 *end);
	bool		(*range_hits) (void *arg, int64 lo, int64 hi);
	const void *write_pck2;
	SiftScopePairMap *(*materialize) (void *arg);
	const void *scan_range;
	uint32		nsingle;
	bool		repeat;
	bool		has_multi;
	bool		lazy_keys;
	int64		first_multi;
};
#define SIFT_EMIT_STREAM_POOL_CAP	(2U * 1024U * 1024U)
typedef struct SiftEmitStreamStitch SiftEmitStreamStitch;
#ifdef SIFT_TESTING
extern bool sift_test_scope_fail_cold_contrib;
#endif
typedef struct SiftMpostCoarse SiftMpostCoarse;
typedef void (*SiftMpostHitCb) (void *arg, int64 member, uint32 gidx);
#ifdef SIFT_TESTING
typedef struct SiftScopeOptStreamStats
{
	int64		dset_stream_reads;
	int64		dset_stream_bytes;
	int64		lazy_group_reads;
	int64		lazy_group_bytes;
	int64		dset_packed_bytes;
	int64		lazy_group_packed_bytes;
	int64		fanout_folds;
	int64		membership_spills;
} SiftScopeOptStreamStats;
extern SiftScopeOptStreamStats sift_f2_scope_opt_stats;
#endif
#endif /* SIFT_COL_SCOPE_INT_H */
