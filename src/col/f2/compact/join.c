/*
 * col/f2/compact/join.c - parts joined as they are (col/f2/compact/compact.h): the granules of parts that follow one another copied into one part, their rows never read.
 */
#include "core/host.h"

#include "col/f2/compact/compact.h"
#include "col/f2/dv_join.h"
#include "col/f2/key_sig.h"
#include "col/f2/kll/kll.h"
#include "col/f2/preagg/v2.h"
#include "core/maint/sched.h"
#include "core/page_io.h"
#include "core/memtrack.h"
#include "core/xid_cache.h"

static bool
can_freeze(const SiftPartDesc *part, FullTransactionId horizon)
{
	SiftXidHorizonCache hc;

	if (!(part->flags & SIFT_PART_FLAG_UNFROZEN) ||
		part->dv_blk != InvalidBlockNumber || !FullTransactionIdEquals(part->min_xid, part->max_xid) || !FullTransactionIdPrecedes(part->max_xid, horizon))
		return false;
	sift_xid_horizon_init(&hc, horizon);
	return sift_xid_horizon_status(&hc, XidFromFullTransactionId(part->max_xid)) == SIFT_H_COMMITTED_OLD;
}

static int
by_key(const void *a, const void *b)
{
	return memcmp((*(const SiftPartDesc *const *) a)->key_lo, (*(const SiftPartDesc *const *) b)->key_lo, SIFT_BOUND_BYTES);
}

/* Part b can follow part a in a joined part: its keys ascend from a's, or neither has a key (their rows have no order to keep); the parts are in the key of the commit (they have one schema) */
bool
sift_compact_part_follows(const SiftPartDesc *a, const SiftPartDesc *b)
{
	return (a->flags & b->flags & SIFT_PART_FLAG_UNKEYED) != 0 || memcmp(a->key_hi, b->key_lo, SIFT_BOUND_BYTES) < 0;
}

/* When N-epoch time_slice is active and a part has non-NULL bounds, verify no granule mixes NULLs in the cut time column. */
static bool
has_mixed_time_nulls(Relation rel, const SiftPartDesc *d, SiftPart *part, const SiftPartSpec *spec, const SiftCompactCut *cut)
{
	uint64		zlen = 0;
	const SiftZone *zones;
	int			tc = spec->time_cols[cut->slot] - 1;

	if (tc < 0 || d->time_min[cut->slot] > d->time_max[cut->slot])
		return false;
	zones = sift_part_read_section(rel, part, SEC_ZONES, &zlen);
	if (zones == NULL)
		return true;
	for (uint32 g = 0; g < part->hdr.ngranules; g++)
		if (zones[(Size) tc * part->hdr.ngranules + g].nnull > 0)
		{
			pfree((void *) zones);
			return true;
		}
	pfree((void *) zones);
	return false;
}

/* The vectors of the parts joined, their granule numbers shifted, written for the new part; the deleters older than the horizon are made plain (res->stripped) */
static void
carry_deletes(Relation rel, uint64 part_id, SiftPart *const *src, const SiftPartDesc *const *at, int n, FullTransactionId horizon, SiftCompactResult *res, SiftPartDesc *out)
{
	SiftDvJoinIn *in = palloc(n * sizeof(SiftDvJoinIn));
	FullTransactionId stripped = InvalidFullTransactionId;
	SiftDv	   *dv;

	for (int i = 0; i < n; i++)
	{
		SiftGranuleDesc *dir = sift_part_granule_dir(rel, src[i]);
		uint16	   *grows = palloc(Max(src[i]->hdr.ngranules, 1) * sizeof(uint16));

		for (uint32 g = 0; g < src[i]->hdr.ngranules; g++)
			grows[g] = dir[g].nrows;
		in[i] = (SiftDvJoinIn) {.dv = at[i]->dv_blk != InvalidBlockNumber ? sift_dv_read(rel, at[i], (uint32) part_id, grows) : NULL,.ngranules = src[i]->hdr.ngranules};
	}
	dv = sift_dv_concat_shifted(in, n, out->part_gen, sift_manifest_new_gen(rel, 1), horizon, &stripped);
	if (dv != NULL)
		(void) sift_dv_write(rel, dv, (uint32) part_id, out);
	res->stripped = sift_fxid_max(res->stripped, stripped);
}

/*
 * Average rows per granule below 1/SIFT_JOIN_MICRO_GRAN_DIV of a full granule
 * indicates a low-memory micro-granule flush (measured ~157 rows/granule at
 * 256kB maintenance_work_mem vs. 1215+ rows/granule at 4MB and 6000 in
 * core/f2/adopt_dv_guard).
 */
#define SIFT_JOIN_MICRO_GRAN_DIV	8

static bool
parts_joinable(Relation rel, SiftPart *const *src, const SiftPartDesc *const *at, int n, bool freeze, bool allow_micro)
{
	uint64	total_rows = 0;
	uint64	total_granules = 0;

	for (int i = 0; i < n; i++)
	{
		if (sift_part_section(src[i], SEC_DERIVED_LIST) != NULL)
			return false;
		total_rows += at[i]->nrows;
		total_granules += src[i]->hdr.ngranules;
	}
	/* Zero-copy join concatenates granules as-is; route low-memory micro-granule runs to merge. */
	if (!allow_micro && n > 1 && total_granules > 0)
	{
		const uint64 gran = (uint64) sift_f2_granule_rows();
		const uint64 packed_granules = (total_rows + gran - 1) / gran;

		if (total_granules > packed_granules + 1 && total_rows < total_granules * (gran / SIFT_JOIN_MICRO_GRAN_DIV))
			return false;
	}
	return sift_parts_joinable(rel, src, n, freeze);
}

bool
sift_compact_parts_joinable(Relation rel, SiftPart *const *src, const SiftPartDesc *const *at, int n, bool freeze)
{
	return parts_joinable(rel, src, at, n, freeze, false);
}

static bool
join_parts(Relation rel, uint64 part_id, const SiftPartDesc **at, int n, const SiftPartSpec *spec, const SiftCompactCut *cut, bool bounds_hold, FullTransactionId horizon, bool keep_level, bool allow_micro,
		   SiftExtent **rel_ext, int *nrel, SiftCompactResult *res, SiftPartDesc *out)
{
	bool		split = sift_epoch_cut_splits(cut, spec);
	int64		ep0 = 0;
	uint32		side;
	uint32		tier0 = at[0]->flags & (SIFT_PART_FLAG_TIME_HOT | SIFT_PART_FLAG_TIME_COLD);
	bool		freeze = n == 1 && can_freeze(at[0], horizon);

	SiftPart  **src = palloc(n * sizeof(SiftPart *));
	SiftPartDesc *sorted = palloc(n * sizeof(SiftPartDesc));
	SiftF2KllBuild *kll = NULL;
	uint16		level = 0;
	uint64		ngranules,
				writer_bytes,
			   *nrows = palloc(n * sizeof(uint64)),
			   *ndead = palloc(n * sizeof(uint64));

	if (split && !sift_epoch_of_part(at[0], cut, bounds_hold, &ep0))
		return false;
	side = split ? sift_epoch_part_flag(cut, ep0) : 0;
	qsort(at, n, sizeof(SiftPartDesc *), by_key);
	for (int i = 0; i < n; i++)
	{
		uint32		tier = at[i]->flags & (SIFT_PART_FLAG_TIME_HOT | SIFT_PART_FLAG_TIME_COLD);
		int64		ep = 0;

		if ((i > 0 && !sift_compact_part_follows(at[i - 1], at[i])) ||
			(split && (!sift_epoch_of_part(at[i], cut, bounds_hold, &ep) || ep != ep0)) ||
			(split && cut->tier && cut->at != PG_INT64_MIN ? tier != 0 && tier != side : tier != tier0))
			return false;
		sorted[i] = *at[i];
		sorted[i].flags = (sorted[i].flags & ~(SIFT_PART_FLAG_TIME_HOT | SIFT_PART_FLAG_TIME_COLD)) | side;
		src[i] = sift_part_open(rel, at[i]->header_blk, at[i]->part_gen, (uint32) part_id);
		src[i]->io_mode = SIFT_IOS_MAINT_SEQ;
		if (split && cut->epoch_kind != SIFT_EPOCH_NONE && has_mixed_time_nulls(rel, at[i], src[i], spec, cut))
			return false;
		level = Max(level, at[i]->level);
		nrows[i] = at[i]->nrows;
		ndead[i] = at[i]->ndead;
		sorted[i].dv_blk = InvalidBlockNumber;
	}
	if (!parts_joinable(rel, src, at, n, freeze, allow_micro) || sift_f2_part_key_sig(rel, src[0]) != sift_f2_spec_key_sig(spec) || (spec->preagg && sift_part_section(src[0], SEC_PREAGG) == NULL) || !sift_dv_join_sparse(nrows, ndead, n, sift_dead_rewrite_pct))
		return false;
	res->new_gen = sift_manifest_new_gen(rel, 1);
	if (spec->kll != NULL && sift_part_section(src[0], SEC_KLL) != NULL && sift_dv_join_keeps_sketch(nrows, ndead, n))
	{
		kll = sift_f2_kll_begin(CurrentMemoryContext, spec->kll, res->new_gen);
		for (int i = 0; i < n; i++)
			if (!sift_f2_kll_merge_part(kll, rel, src[i], at[i]))
			{
				sift_f2_kll_free(kll);
				return false;
			}
	}
	*out = sift_part_write_joined(rel, (uint32) part_id, res->new_gen, keep_level ? level : Min(level + 1, SIFT_MAX_PART_LEVEL), src, sorted, n, freeze,
								  spec->preagg_decl, kll, &ngranules, &writer_bytes);
	for (int i = 0; i < n; i++)
	{
		res->rows_in += at[i]->nrows;
		sift_compact_release_part(src[i], rel_ext, nrel);
	}
	carry_deletes(rel, part_id, src, at, n, horizon, res, out);
	if (freeze)
	{
		res->stripped = sift_fxid_max(res->stripped, at[0]->max_xid);
		res->frozen = at[0]->nrows;
	}
	res->rows_out = res->rows_in;
	res->granules_copied = res->granules_written = ngranules;
	res->writer_bytes = writer_bytes;
	res->bytes_out = out->nbytes;
	sift_maint_objects(out->nbytes);
	return true;
}


static bool
join_parts_in_scratch(Relation rel, uint64 part_id, const SiftPartDesc **at, int n, const SiftPartSpec *spec, const SiftCompactCut *cut, bool bounds_hold, FullTransactionId horizon,
					  bool keep_level, bool allow_micro, SiftExtent **rel_ext, int *nrel, SiftCompactResult *res, SiftPartDesc *out)
{
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift compact join inputs");
	MemoryContext old = MemoryContextSwitchTo(scratch);
	bool		joined = join_parts(rel, part_id, memcpy(palloc(n * sizeof(*at)), at, n * sizeof(*at)), n, spec, cut, bounds_hold, horizon, keep_level, allow_micro, rel_ext, nrel, res, out);

	MemoryContextSwitchTo(old);
	sift_mem_delete_release(scratch);
	return joined;
}

bool
sift_compact_join_parts_at_level(Relation rel, uint64 part_id, const SiftPartDesc **at, int n, const SiftPartSpec *spec, const SiftCompactCut *cut, bool bounds_hold, FullTransactionId horizon,
								 bool keep_level, SiftExtent **rel_ext, int *nrel, SiftCompactResult *res, SiftPartDesc *out)
{
	return join_parts_in_scratch(rel, part_id, at, n, spec, cut, bounds_hold, horizon, keep_level, false, rel_ext, nrel, res, out);
}

bool
sift_compact_join_parts(Relation rel, uint64 part_id, const SiftPartDesc **at, int n, const SiftPartSpec *spec, const SiftCompactCut *cut, bool bounds_hold, FullTransactionId horizon,
						SiftExtent **rel_ext, int *nrel, SiftCompactResult *res, SiftPartDesc *out)
{
	/* Pack unkeyed low-memory output flushes so per-part page slack does not blow up disk amplification. */
	const bool	allow_micro = n > 0 && (at[0]->flags & SIFT_PART_FLAG_UNKEYED) != 0;

	return join_parts_in_scratch(rel, part_id, at, n, spec, cut, bounds_hold, horizon, false, allow_micro, rel_ext, nrel, res, out);
}
