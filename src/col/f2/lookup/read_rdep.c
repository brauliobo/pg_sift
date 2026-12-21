#include "postgres.h"
#include "core/bounds.h"

#include "access/table.h"
#include "optimizer/optimizer.h"
#include "storage/lmgr.h"
#include "utils/snapmgr.h"
#include "agg/safety.h"
#include "col/f2/journal.h"
#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/lookup/raw_cube.h"
#include "port/pg_bitutils.h"
#include "col/f2/lookup/decl.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/stats_test.h"
#include "col/granule/part/int.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/span.h"
#include "core/steps.h"


static void
rdep_mark_dirty_keys(const SiftDerivedListPart *dlp, uint64 spec64, uint8 domain,
					 const int64 *keys, uint32 n, SiftRdepBmCtx *ctx)
{
	SIFT_LINEAR_WALK(key_w, n);

	for (uint32 i = 0; i < n; i++)
	{
		SIFT_WALK_STEP(key_w);
		if (domain == SIFT_RDEP_DOMAIN_LOOKUP_ENTITY)
			(void) sift_rdep_lookup_i64(dlp->rdep_data, dlp->rdep_len, domain, spec64,
										keys[i], sift_rdep_mark_bm, ctx);
		else
			(void) sift_rdep_lookup_hash(dlp->rdep_data, dlp->rdep_len, domain, spec64,
										 (uint64) keys[i], NULL, 0,
										 sift_rdep_mark_bm, ctx);
	}
}

bool
sift_lookup_rdep_dirty_granules(const SiftDerivedListPart *dlp, uint32 ng,
								const SiftLookupDirtyView *dirty,
								uint8 **dirty_bm_out, uint32 *nchanged_out)
{
	uint64		spec64;
	SiftRdepBmCtx ctx;

	*dirty_bm_out = NULL;
	*nchanged_out = 0;
	if (dlp == NULL || dlp->rdep_data == NULL || dirty == NULL || ng == 0)
		return false;
	if (!dirty->entity_unchanged && (!dirty->entity_exact || dirty->entity_unkeyed_add))
		return false;
	if (!dirty->lookup_unchanged && !dirty->lookup_exact)
		return false;
	spec64 = sift_kj_make_spec(dlp->hdr.lk_attr_attnum, dlp->hdr.lk_key_attnum[0], dlp->hdr.lk_key_attnum[1]);
	SIFT_PREAGG_STAT_ADD(rdep_payload_evals, 1);
	ctx = (SiftRdepBmCtx) {.bm = palloc0((ng + 7) / 8), .limit = ng, .nset = 0};
	(void) sift_rdep_lookup_i64(dlp->rdep_data, dlp->rdep_len,
								SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0,
								sift_rdep_mark_bm, &ctx);
	if (!dirty->entity_unchanged)
		rdep_mark_dirty_keys(dlp, spec64, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
							 dirty->entity_ids.keys, dirty->entity_ids.n, &ctx);
	if (!dirty->lookup_unchanged)
		rdep_mark_dirty_keys(dlp, spec64, SIFT_RDEP_DOMAIN_LOOKUP_MAP,
							 dirty->map_hashes.keys, dirty->map_hashes.n, &ctx);
	SIFT_PREAGG_STAT_ADD(logical_slices_changed, ctx.nset);
	*dirty_bm_out = ctx.bm;
	*nchanged_out = ctx.nset;
	return true;
}

bool
sift_lookup_granule_current_rdep(const SiftDerivedListPart *src, uint32 g,
								 SiftDerivedListCache *cache)
{
	SiftDerivedListPart *msrc = unconstify(SiftDerivedListPart *, src);

	if (!sift_derived_list_granule_dependent(src, g))
	{
		SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
		return true;
	}
	if (!msrc->rdep_dirty_ready)
	{
		const SiftLookupDirtyView *dirty = sift_derived_list_dirty_view(cache, &src->hdr);
		uint32		nchanged = 0;
		MemoryContext old = MemoryContextSwitchTo(msrc->cx);

		(void) sift_lookup_rdep_dirty_granules(src, src->part->hdr.ngranules, dirty,
											   &msrc->rdep_dirty_bm, &nchanged);
		MemoryContextSwitchTo(old);
		msrc->rdep_dirty_ready = true;
	}
	if (msrc->rdep_dirty_bm != NULL && (msrc->rdep_dirty_bm[g >> 3] & (1U << (g & 7))) == 0)
	{
		SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
		return true;
	}
	{
		const bool	unchanged = sift_derived_list_refs_match(src, g, cache, NULL);

		if (unchanged)
			SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
		return unchanged;
	}
}

static bool
slot_current(const SiftDerivedListPart *src, uint32 g, SiftDerivedListCache *cache, bool require_same_route,
			 const uint8 *dirty_bm)
{
	bool		route_changed = false;
	bool		unchanged;

	if (dirty_bm != NULL && (dirty_bm[g >> 3] & (1U << (g & 7))) == 0)
	{
		SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
		return true;
	}
	unchanged = !sift_derived_list_granule_dependent(src, g) ||
		sift_derived_list_refs_match(src, g, cache, require_same_route ? &route_changed : NULL);
	if (unchanged && !route_changed)
		SIFT_PREAGG_STAT_ADD(lookup_exact_matches, 1);
	MemoryContextReset(cache->scratch_cx);
	return unchanged && !route_changed;
}

bool
sift_lookup_refs_current_rdep(const SiftDerivedListPart *src,
							  uint32 first_slot, uint32 nslots,
							  SiftDerivedListCache *cache,
							  bool require_same_route)
{
	const uint32 ng = src->part->hdr.ngranules;
	uint8	   *dirty_bm;
	uint32		nchanged;
	bool		current = true;

	if ((uint64) first_slot + nslots > ng)
		return false;
	(void) sift_lookup_rdep_dirty_granules(src, ng, sift_derived_list_dirty_view(cache, &src->hdr), &dirty_bm, &nchanged);
	for (uint32 g = first_slot; current && g < first_slot + nslots; g++)
		current = slot_current(src, g, cache, require_same_route, dirty_bm);
	if (dirty_bm != NULL)
		pfree(dirty_bm);
	return current;
}

uint8 *
sift_derived_list_stale_slots(const SiftListLookupSource *source, int ncols, SiftDerivedListBuildView *view,
							  const SiftDerivedListPart *src, struct SiftJournalVerdict *verdict)
{
	const uint32 ng = src->part->hdr.ngranules;
	SiftDerivedListCache *cache;
	uint8	   *stale;
	uint8	   *dirty_bm;
	uint32		nchanged;

	if (view == NULL || view->snapshot == NULL || !sift_derived_list_matches_view(src, view))
		return NULL;
	stale = palloc0(ng / 8 + 1);
	if (sift_derived_list_stamps_current(verdict, src, view->snapshot))
		return stale;
	if ((cache = sift_derived_list_view_cache(source, ncols, view)) == NULL)
	{
		pfree(stale);
		return NULL;
	}
	(void) sift_lookup_rdep_dirty_granules(src, ng, sift_derived_list_dirty_view(cache, &src->hdr), &dirty_bm, &nchanged);
	for (uint32 g = 0; g < ng; g++)
		if (!slot_current(src, g, cache, true, dirty_bm))
			stale[g >> 3] |= 1U << (g & 7);
	if (dirty_bm != NULL)
		pfree(dirty_bm);
	return stale;
}

typedef struct SiftDerivedListViewPack
{
	SiftDerivedListStamps stamps;
	SiftDerivedListHdr header;
	Size		probe_bytes;
	Size		where_bytes;
} SiftDerivedListViewPack;

Size
sift_derived_list_view_pack_size(const SiftDerivedListBuildView *view)
{
	Size		where_bytes;

	if (view == NULL)
		return 0;
	where_bytes = view->where != NULL ? strlen(view->where) + 1 : 0;
	return add_size(sizeof(SiftDerivedListViewPack),
					add_size(view->probe_bytes, where_bytes));
}

void
sift_derived_list_view_pack(const SiftDerivedListBuildView *view, void *buf)
{
	SiftDerivedListViewPack meta;
	char	   *tail = (char *) buf + sizeof(meta);

	meta.stamps = view->stamps;
	meta.header = view->header;
	meta.probe_bytes = view->probe_bytes;
	meta.where_bytes = view->where != NULL ? strlen(view->where) + 1 : 0;
	memcpy(buf, &meta, sizeof(meta));
	if (meta.probe_bytes > 0)
		memcpy(tail, view->probe, meta.probe_bytes);
	if (meta.where_bytes > 0)
		memcpy(tail + meta.probe_bytes, view->where, meta.where_bytes);
}

SiftDerivedListBuildView *
sift_derived_list_view_unpack(const void *buf, Size len, Snapshot snapshot, MemoryContext cx)
{
	SiftDerivedListViewPack meta;
	const char *tail = (const char *) buf + sizeof(meta);
	SiftDerivedListBuildView *view;

	if (len == 0)
		return NULL;
	memcpy(&meta, buf, sizeof(meta));
	view = MemoryContextAllocZero(cx, sizeof(*view));
	view->snapshot = snapshot;
	view->stamps = meta.stamps;
	view->header = meta.header;
	if (meta.probe_bytes > 0)
		view->probe = (const SiftDerivedLookupProbe *) tail;
	view->probe_bytes = meta.probe_bytes;
	if (meta.where_bytes > 0)
		view->where = MemoryContextStrdup(cx, tail + meta.probe_bytes);
	view->cx = cx;
	return view;
}
