/*
 * col/f2/cube/part_contrib.h - partition ownership lookups and per-(key, partition)
 * full-shape contribution cubes (SEC_SCOPE_PART_OWNER, SEC_SCOPE_PART_CONTRIB).
 */
#ifndef SIFT_COL_CUBE_PART_CONTRIB_H
#define SIFT_COL_CUBE_PART_CONTRIB_H

#include "col/f2/cube/int.h"
#include "core/memtrack.h"

static inline void *
sift_scope_grow_array(void *data, uint32 *cap, Size width, const char *what)
{
	const Size bytes = sift_alloc_grow(*cap * width, ((Size) *cap + 1) * width, what);

	SIFT_REGROW_IN(CurrentMemoryContext, data, bytes);
	*cap = bytes / width;
	return data;
}

static inline bool
sift_scope_is_native_v3(const SiftScopeMeta *m)
{
	return m != NULL &&
		m->hdr.version == SIFT_SCOPE_META_VER_V3 &&
		(m->hdr.flags & SIFT_SMETA_NATIVE_V3) != 0 &&
		m->part_dir.len >= sizeof(ScopeRootV3);
}

/* Under L1_MEAS_ONLY, L1 nodes omit only dims/rollups/dsets; when none exist, L1 is already full-shape. */
static inline bool
sift_shape_needs_pcontrib(SiftScopeShape shape)
{
	return shape.ndims > 0 || shape.nrollups > 0 || shape.ndsets > 0;
}

#define SIFT_SCOPE_PART_ALIGN_GRANS	6

extern uint64 sift_scope_part_owner_at(const SiftScopeMeta *m, uint32 i);
/* The partition of granule gidx; order: the parts by base (sift_scope_parts_base_order), NULL when they already ascend */
extern uint64 sift_scope_part_id_in(const SiftScopePartMapEntry *parts, const uint32 *order, const uint64 *owners, uint32 nparts, uint32 gidx);
extern uint64 sift_scope_granule_part_id(const SiftScopeMeta *m, uint32 gidx);
extern bool sift_u64_in_sorted(const uint64 *v, uint32 n, uint64 x);
extern uint32 sift_u64_sort_dedup(uint64 *v, uint32 n);

extern void sift_pcontrib_encode(const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months,
								 const SiftScopeDayTable *days, const SiftScopeCubeAcc *excl_all,
								 const SiftScopeMonthTable *excl_months, const SiftScopeDayTable *excl_days,
								 StringInfo out);
extern bool sift_pcontrib_encode_l2(const SiftScopeMeta *m, const SiftScopeL2Root *r, uint32 ord, StringInfo out);
extern bool sift_pcontrib_fold_blob(const char *bytes, uint32 len, SiftScopeShape shape,
									bool has_time, bool dual_excl,
									SiftScopeCubeAcc *all, SiftScopeMonthTable *months,
									SiftScopeDayTable *days, SiftKeyExcl **excl);

extern void sift_pcontrib_key_range(const SiftScopeSection *sec, const SiftScopePartContribHdr *hdr,
									uint32 key_ord, uint32 *lo_out, uint32 *hi_out);
extern bool sift_pcontrib_load_cold(const SiftScopeMeta *old, const SiftScopeL2Root *r, uint32 old_ord,
									const uint64 *dirty_parts, uint32 ndirty_parts,
									SiftScopeShape shape,
									SiftScopeCubeAcc **kept_all, SiftScopeMonthTable **kept_months,
									SiftScopeDayTable **kept_days, SiftKeyExcl **kept_excl);

typedef struct SiftPcwPools
{
	MemoryContextCallback reset_cb;
	SiftScopePool blob_pool;
	SiftScopePool dir_pool;
	SiftScopeSort entry_sort;
} SiftPcwPools;

typedef struct SiftPartContribWriter
{
	MemoryContext cx;
	MemoryContext own_cx;
	SiftScopePoolBudget local_budget;
	SiftPcwPools *p;
	uint64		pool_inline;
	uint32		nentries;
	bool		inited;
} SiftPartContribWriter;

extern void sift_pcw_init_budget(SiftPartContribWriter *w, MemoryContext cx, uint64 pool_inline, SiftScopePoolBudget *budget);
typedef struct SiftPcontribCursor
{
	const SiftScopeSection *dir_sec;
	const SiftScopeSection *blob_sec;
	uint64		dir_off;
	uint32		nentries;
	uint32		pos;
	uint32		next_key_ord;
	bool		is_v3;
	bool		has_next;
} SiftPcontribCursor;

extern void sift_pcw_copy_key_filtered(SiftPartContribWriter *w, uint32 dst_ord,
									   const SiftScopeMeta *src, const SiftScopeL2Root *src_root, uint32 src_ord,
									   const uint64 *skip_parts, uint32 nskip,
									   SiftPcontribCursor *cur, bool skip_single_part);
extern void sift_pcw_finish(SiftPartContribWriter *w, SiftScopeShape shape, bool has_time, bool dual_excl,
							bool drop_single_part, SiftScopeSection *out_sec);
extern void sift_pcontrib_merge_sources(const SiftScopeMergeJob *job, SiftPartContribWriter *pcw,
										uint64 pool_limit, SiftScopeSection *out_sec);
extern bool sift_refresh_all_parts_dirty(const SiftRefreshJob *job);

extern bool sift_plan_drops_part_local(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec,
									   SiftKeyPlan *p, bool force_local);
/* Whether id leaves distinct set d of the cube of month (SIFT_SCOPE_NO_MONTH: of every month) of partition part_id (0: of every partition) */
typedef struct SiftDsetGone
{
	bool		(*fn) (const void *arg, uint32 d, int64 id, int32 month, uint64 part_id);
	const void *arg;
} SiftDsetGone;

/* Row r of rows into the cubes of dst, its excluded ones (is_excl) when the scope keeps them */
extern void sift_scope_keep_l2(SiftKeyPlan *p, SiftKeySubState *l2);

/* A level-0 slice a kept node still names, written again with the rows it keeps (entry.cube_len bytes) */
typedef struct SiftSliceSwap
{
	uint32		slice_id;
	SiftScopeL0SliceEntry entry;
	char	   *bytes;
} SiftSliceSwap;

/*
 * The plan of a key that only lost rows (SiftScopeDirty.rows_only): the rows spec->taken_src reads of the granules taken (ascending) leave
 * its nodes, cubes and partition contributions, those of them src still counts (spec->moves) come back with its values, and src gives the
 * slices of those granules again; live (ascending) holds every granule of
 * its members, whose rows in src keep a distinct id. False: a bound or a distinct set of what stays is not known from them, and the key is
 * repaired as before
 */
extern bool sift_scope_take_rows(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, const SiftScopePairMap *pm,
								 const SiftScopeDirty *d, const SiftScopeGranSource *src, const uint32 *taken, uint32 ntaken,
								 const uint32 *live, uint32 nlive, SiftKeyPlan *p, SiftRefreshJob *job);
extern void sift_scope_free_taken(SiftKeyPlan *p);
/* For each of the nl0 slices of the old object, the swap a plan holds for it (NULL: none) */
extern const SiftSliceSwap **sift_scope_slice_swaps(const SiftKeyPlan *plans, uint32 nplans, uint32 nl0);
struct SiftPartSubCtx;
extern bool sift_psub_add_many(struct SiftPartSubCtx *ctx, uint64 pid, const SiftKeySubState *adds, uint32 n);
/* The rows of state g into dst, of the same shape */
#ifdef SIFT_TESTING
extern bool sift_test_scope_fail_cold_contrib;
#endif

#endif							/* SIFT_COL_CUBE_PART_CONTRIB_H */
