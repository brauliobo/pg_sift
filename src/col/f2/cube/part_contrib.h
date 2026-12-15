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
extern uint64 sift_scope_part_id_in(const SiftScopePartMapEntry *parts, const uint64 *owners, uint32 nparts, uint32 gidx);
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
extern uint64 sift_pcontrib_unreachable_bytes(const SiftScopeSection *sec);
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
extern void sift_pcw_copy_key_filtered(SiftPartContribWriter *w, uint32 dst_ord,
									   const SiftScopeMeta *src, const SiftScopeL2Root *src_root, uint32 src_ord,
									   const uint64 *skip_parts, uint32 nskip);
extern void sift_pcw_finish(SiftPartContribWriter *w, SiftScopeShape shape, bool has_time, bool dual_excl,
							bool drop_single_part, SiftScopeSection *out_sec);
extern void sift_pcontrib_merge_sources(const SiftScopeMergeJob *job, SiftPartContribWriter *pcw,
										uint64 pool_limit, SiftScopeSection *out_sec);
extern bool sift_refresh_all_parts_dirty(const SiftRefreshJob *job);
extern bool sift_plan_drops_part_local(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec,
									   SiftKeyPlan *p, bool force_local);

#endif							/* SIFT_COL_CUBE_PART_CONTRIB_H */
