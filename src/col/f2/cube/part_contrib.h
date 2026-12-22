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

static inline bool
sift_scope_is_part_aligned(const SiftScopeMeta *m)
{
	if (sift_scope_is_native_v3(m))
		return true;
	return m != NULL &&
		(m->hdr.flags & SIFT_SMETA_PART_ALIGNED) != 0 &&
		m->part_owner.len == (uint64) m->hdr.nparts * sizeof(uint64);
}

/* Under L1_MEAS_ONLY, L1 nodes omit only dims/rollups/dsets; when none exist, L1 is already full-shape. */
static inline bool
sift_shape_needs_pcontrib(SiftScopeShape shape)
{
	return shape.ndims > 0 || shape.nrollups > 0 || shape.ndsets > 0;
}

static inline bool
sift_part_ids_has_multi(const uint64 *part_ids, uint32 n)
{
	uint64		first = 0;

	if (part_ids == NULL || n < 2)
		return false;
	for (uint32 i = 0; i < n; i++)
	{
		if (part_ids[i] == 0)
			continue;
		if (first == 0)
			first = part_ids[i];
		else if (part_ids[i] != first)
			return true;
	}
	return false;
}

#define SIFT_SCOPE_PART_ALIGN_GRANS	6

static inline bool
sift_part_counts_allow_part_align(uint32 ndistinct, uint64 total_grans)
{
	return ndistinct <= 8 || total_grans >= (uint64) ndistinct * SIFT_SCOPE_PART_ALIGN_GRANS;
}

static inline bool
sift_parts_allow_part_align(const SiftScopePartMapEntry *parts, const uint64 *part_ids, uint32 nparts)
{
	uint64		total_grans = 0;
	uint32		ndistinct = 0;
	uint64		prev = 0;

	if (part_ids == NULL || nparts == 0)
		return false;
	for (uint32 i = 0; i < nparts; i++)
	{
		total_grans += parts[i].ngranules;
		if (part_ids[i] != 0 && part_ids[i] != prev)
		{
			prev = part_ids[i];
			ndistinct++;
		}
	}
	return sift_part_counts_allow_part_align(ndistinct, total_grans);
}

extern uint64 sift_scope_part_owner_at(const SiftScopeMeta *m, uint32 i);
/* The indexes of parts ascending by base granule: a native v3 part map lists the parts by partition, not by base */
extern uint32 *sift_scope_parts_base_order(const SiftScopePartMapEntry *parts, uint32 nparts);
/* The partition of granule gidx; order: the parts by base (sift_scope_parts_base_order), NULL when they already ascend */
extern uint64 sift_scope_part_id_in(const SiftScopePartMapEntry *parts, const uint32 *order, const uint64 *owners, uint32 nparts, uint32 gidx);
extern uint64 sift_scope_granule_part_id(const SiftScopeMeta *m, uint32 gidx);
extern uint64 sift_scope_node_part_id(const SiftScopeMeta *m, const SiftScopeL1Node *nd);
extern bool sift_u64_in_sorted(const uint64 *v, uint32 n, uint64 x);
extern uint32 sift_u64_sort_dedup(uint64 *v, uint32 n);

static inline uint32
sift_pcontrib_hdr_size(const SiftScopePartContribBlobHdr *bh)
{
	return (uint32) sizeof(*bh) +
		((bh->flags & SIFT_PCONTRIB_FLAG_BOUNDS) ? (uint32) sizeof(SiftScopePartContribBounds) : 0u);
}

static inline bool
sift_pcontrib_fill_bounds(const SiftScopeMonthTable *months, const SiftScopeDayTable *days,
						  uint32 months_len, uint32 days_len, SiftScopePartContribBounds *b)
{
	bool		have_m = false,
				have_d = false;

	*b = (SiftScopePartContribBounds) {
		.min_month = PG_INT32_MAX, .max_month = PG_INT32_MIN,
		.min_day = PG_INT32_MAX, .max_day = PG_INT32_MIN,
		.sub_span_bytes = months_len + days_len
	};
	if (months != NULL)
		for (uint32 i = 0; i < months->n; i++)
			if (months->e[i].cube.row_count > 0)
			{
				const int32 mid = months->e[i].month_id;

				if (!have_m || mid < b->min_month)
					b->min_month = mid;
				if (!have_m || mid > b->max_month)
					b->max_month = mid;
				have_m = true;
				b->sub_blocks++;
			}
	if (days != NULL)
		for (uint32 i = 0; i < days->n; i++)
			if (days->e[i].row_count > 0)
			{
				const int32 did = days->e[i].day_id;

				if (!have_d || did < b->min_day)
					b->min_day = did;
				if (!have_d || did > b->max_day)
					b->max_day = did;
				have_d = true;
				b->sub_blocks++;
			}
	return have_m || have_d;
}

static inline void
sift_pcontrib_write_hdr(StringInfo out, int hdr_pos, const SiftScopePartContribBlobHdr *hdr,
						SiftScopePartContribBounds *bounds, bool has_bounds)
{
	memcpy(out->data + hdr_pos, hdr, sizeof(*hdr));
	if (has_bounds)
	{
		bounds->sub_span_bytes = hdr->months_len + hdr->days_len;
		memcpy(out->data + hdr_pos + sizeof(*hdr), bounds, sizeof(*bounds));
	}
}

extern void sift_pcontrib_free_excl(SiftKeyExcl **ex);
extern uint64 sift_pcontrib_single_part_id(const SiftScopeMeta *m, const SiftScopeL2Root *r);
extern void sift_pcontrib_encode_state(SiftScopeCubeAcc *all, SiftScopeMonthTable *months,
									   SiftKeyExcl **excl, StringInfo out);
extern void sift_pcontrib_encode(const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months,
								 const SiftScopeDayTable *days, const SiftScopeCubeAcc *excl_all,
								 const SiftScopeMonthTable *excl_months, const SiftScopeDayTable *excl_days,
								 StringInfo out);
extern bool sift_pcontrib_encode_l2(const SiftScopeMeta *m, const SiftScopeL2Root *r, uint32 ord, StringInfo out);
extern bool sift_pcontrib_fold_blob(const char *bytes, uint32 len, SiftScopeShape shape,
									bool has_time, bool dual_excl,
									SiftScopeCubeAcc *all, SiftScopeMonthTable *months,
									SiftScopeDayTable *days, SiftKeyExcl **excl);

extern bool sift_pcontrib_read_hdr(const SiftScopeSection *sec, SiftScopePartContribHdr *hdr);
extern void sift_pcontrib_key_range(const SiftScopeSection *sec, const SiftScopePartContribHdr *hdr,
									uint32 key_ord, uint32 *lo_out, uint32 *hi_out);
extern bool sift_scope_fold_node_days(const SiftScopeMeta *m, const SiftScopeL1Node *nd, bool excl, SiftScopeDayTable *days);
extern bool sift_pcontrib_fold_cold_l1(const SiftScopeMeta *old, const SiftScopeL2Root *r,
									   const uint64 *dirty_parts, uint32 ndirty_parts,
									   SiftScopeShape shape, bool fold_cubes, bool fold_days, bool dual,
									   SiftScopeCubeAcc **kept_all, SiftScopeMonthTable **kept_months,
									   SiftScopeDayTable **kept_days, SiftKeyExcl **kept_excl);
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

extern void sift_pcw_init(SiftPartContribWriter *w, MemoryContext cx, uint64 pool_inline);
extern void sift_pcw_init_budget(SiftPartContribWriter *w, MemoryContext cx, uint64 pool_inline, SiftScopePoolBudget *budget);
extern void sift_pcw_close(SiftPartContribWriter *w);
extern void sift_pcw_abort(SiftPartContribWriter *w);
extern void sift_pcw_add_bytes(SiftPartContribWriter *w, uint32 key_ord, uint64 part_id,
							   const char *bytes, uint32 len);
extern void sift_pcw_copy_section(SiftPartContribWriter *w, uint32 key_ord, uint64 part_id,
								  const SiftScopeSection *sec, uint64 off, uint32 len);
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

extern void sift_pcontrib_cursor_init(SiftPcontribCursor *cur, const SiftScopeMeta *m);
extern void sift_pcw_copy_key_filtered(SiftPartContribWriter *w, uint32 dst_ord,
									   const SiftScopeMeta *src, const SiftScopeL2Root *src_root, uint32 src_ord,
									   const uint64 *skip_parts, uint32 nskip,
									   SiftPcontribCursor *cur, bool skip_single_part);
extern void sift_pcw_finish(SiftPartContribWriter *w, SiftScopeShape shape, bool has_time, bool dual_excl,
							bool drop_single_part, SiftScopeSection *out_sec);
extern void sift_pcontrib_merge_sources(const SiftScopeMergeJob *job, SiftPartContribWriter *pcw,
										uint64 pool_limit, SiftScopeSection *out_sec);
extern bool sift_refresh_all_parts_dirty(const SiftRefreshJob *job);
static inline bool
sift_gran_in_ranges(const SiftScopeGranRange *r, uint32 n, uint32 g)
{
	uint32		lo = 0, hi = n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (g >= r[mid].hi) lo = mid + 1;
		else hi = mid;
	}
	return lo < n && g >= r[lo].lo;
}

extern void sift_plan_key_repair(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec,
								 const SiftScopePairMap *pm, const SiftScopeDirty *dirty,
								 const SiftScopeGranSource *src, const SiftScopeGranRange *retired, uint32 nretired,
								 SiftKeyPlan *p, uint64 *sub_granules,
								 uint64 *exact_grans_out, uint64 *after_part_grans_out);
extern bool sift_plan_drops_part_local(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec,
									   SiftKeyPlan *p, bool force_local);
extern bool sift_scope_sub_gran_into(SiftKeySubState *dst, const SiftKeySubState *g,
									 SiftScopeSubLoss *loss_all, bool *time_all,
									 SiftScopeSubLoss *loss_mo, bool *time_mo,
									 SiftScopeSubLoss *loss_day, bool *time_day,
									 SiftScopeSubLoss *loss_ex, bool *time_ex, bool sub_days);
/* Whether id leaves distinct set d of the cube of month (SIFT_SCOPE_NO_MONTH: of every month) of partition part_id (0: of every partition) */
typedef struct SiftDsetGone
{
	bool		(*fn) (const void *arg, uint32 d, int64 id, int32 month, uint64 part_id);
	const void *arg;
} SiftDsetGone;

/* The ids of the members of dirty leave every distinct set: the granules a refresh passes over add back those that stay */
extern SiftDsetGone sift_dset_gone_dirty(const SiftScopeDirty *dirty);
extern void sift_scope_sub_dsets_exact(SiftKeySubState *st, const SiftDsetGone *gone, uint64 part_id,
									   SiftScopeSubLoss *loss_all, SiftScopeSubLoss *loss_mo,
									   SiftScopeSubLoss *loss_ex);
/* Row r of rows into the cubes of dst, its excluded ones (is_excl) when the scope keeps them */
extern void sift_scope_fold_row(SiftKeySubState *dst, const SiftScopeRows *rows, uint32 r, const SiftScopeDictMap *map,
								const double (*bin_cut)[2], bool is_excl);
extern void sift_scope_keep_l2(SiftKeyPlan *p, SiftKeySubState *l2);
extern bool sift_scope_load_l2_state(const SiftScopeMeta *old, const SiftScopeL2Root *r, uint32 ord, SiftKeySubState *l2);
/* nd plus the measures of adds ([ngrans], NULL: none) less the cubes of grans and the refs of dirty_mask, into out; false when a bound of
 * what stays is lost (time_widened: a day bound) */
extern bool sift_scope_patch_node(const SiftScopeMeta *old, const SiftScopeL1Node *nd, uint64 dirty_mask,
								  const SiftKeySubState *grans, uint32 ngrans, const SiftKeySubState *adds,
								  const SiftScopeGranRef *ref_overrides, SiftScopeShape l1_sh,
								  bool has_time, bool dual_excl, SiftKeyNodeRec *out, bool *time_widened);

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
extern bool sift_scope_patch_membership(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec, const SiftScopePairMap *pm,
										const SiftScopeDirty *d, const SiftScopeGranSource *src,
										const uint32 *hits, uint32 nhits, SiftKeyPlan *p, SiftRefreshJob *job);
extern void sift_scope_free_taken(SiftKeyPlan *p);
/* For each of the nl0 slices of the old object, the swap a plan holds for it (NULL: none) */
extern const SiftSliceSwap **sift_scope_slice_swaps(const SiftKeyPlan *plans, uint32 nplans, uint32 nl0);
struct SiftPartSubCtx;
extern struct SiftPartSubCtx *sift_psub_begin(const SiftScopeMeta *old, const SiftKeyPlan *p, uint32 ord, const SiftKeySubState *l2);
extern bool sift_psub_sub(struct SiftPartSubCtx *ctx, uint64 pid, const SiftKeySubState *g);
extern bool sift_psub_sub_many(struct SiftPartSubCtx *ctx, uint64 pid, const SiftKeySubState *grans, uint32 ng);
extern bool sift_psub_add_many(struct SiftPartSubCtx *ctx, uint64 pid, const SiftKeySubState *adds, uint32 n);
/* The rows of state g into dst, of the same shape */
extern void sift_scope_add_gran_into(SiftKeySubState *dst, const SiftKeySubState *g);
extern bool sift_psub_finish(struct SiftPartSubCtx *ctx, const SiftDsetGone *gone, const SiftKeySubState *l2, SiftKeyPlan *p);
extern void sift_psub_free(struct SiftPartSubCtx *ctx);
#ifdef SIFT_TESTING
extern bool sift_test_scope_fail_cold_contrib;
#endif

#endif							/* SIFT_COL_CUBE_PART_CONTRIB_H */
