/*
 * col/f2/build/commit.c - build state accessors, ranged part recording, and
 * single batched manifest commit for streaming F2 builds.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "utils/memutils.h"

#include "miscadmin.h"

#include "col/f2/build/int.h"
#include "col/f2/build/p1_summary.h"
#include "col/f2/part/format.h"
#include "col/f2/scope/scope.h"
#include "col/f2/build/stream_write.h"
#include "col/f2/del/delete.h"
#include "col/f2/store/store.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/manifest/manifest.h"
#include "core/memtrack.h"

void
sift_f2_build_use_ranges(SiftF2Build *bs, const SiftF2BuildRange *ranges, int n)
{
	pfree((void *) bs->splits);
	bs->splits = ranges;
	bs->ranges = n;
}

void
sift_f2_build_use_range_out(SiftF2Build *bs, SiftF2BuildRangeOut *out)
{
	bs->range_out = out;
}

void
sift_f2_build_refresh_budget(SiftF2Build *bs, int nparticipants)
{
	bool		sort = sift_f2_build_needs_unique_sort(bs);

	bs->nparticipants = nparticipants;
	bs->budget = sift_f2_build_budget(nparticipants, sort ? 2 : 1);
}

void
sift_f2_build_stage_begin(SiftF2Build *bs, bool parallel, bool direct_spill, Size est_stage_bytes,
						  int worker_id, int nparticipants,
						  dsa_area *dsa, SharedFileSet *fileset, SiftF2StageWorkerSlot *slots,
						  pg_atomic_uint64 *shared_pool_used
#ifdef SIFT_TESTING
						  ,SiftF2StageStats *stats
#endif
)
{
	MemoryContext old = MemoryContextSwitchTo(bs->cx);

	sift_phase_visit(sift_resource_id(col_build_stage, f2_build_stage_begin_visits, count));
	if (!parallel)
		bs->range_out = palloc0_array(SiftF2BuildRangeOut, bs->ranges);
	bs->stage = sift_f2_stage_begin(bs->index, bs->f, bs->splits, bs->ranges, bs->budget, parallel,
									direct_spill, est_stage_bytes,
									worker_id, nparticipants, dsa, fileset, slots,
									shared_pool_used
#ifdef SIFT_TESTING
									,stats
#endif
		);
	MemoryContextSwitchTo(old);
}

struct SiftP1WorkerSummary *
sift_f2_build_stage_p1_summary(const SiftF2Build *bs)
{
	return bs->stage != NULL ? sift_f2_stage_p1_summary(bs->stage) : NULL;
}

void
sift_f2_build_stage_set_shared_codecs(SiftF2Build *bs, struct SiftBuildSharedCodecs *sc)
{
	if (bs->stage != NULL)
		sift_f2_stage_set_shared_codecs(bs->stage, sc);
}

void
sift_f2_build_stage_plan_claims(const SiftF2Build *bs, SiftF2StageClaims *claims)
{
	sift_f2_stage_plan_claims(bs->stage, claims);
}

void
sift_f2_build_stage_merge(SiftF2Build *bs, SiftF2StageClaims *claims)
{
	if (bs->stage == NULL)
		return;
	if (claims != NULL)
		sift_f2_stage_merge_parallel(bs->stage, bs, claims);
	else
		sift_f2_stage_merge_serial(bs->stage, bs);
	if (bs->fuse != NULL)
		sift_f2_scope_fuse_flush(bs->fuse);
}

void
sift_f2_build_stage_end(SiftF2Build *bs)
{
	SiftF2Stage *st = bs->stage;

	bs->stage = NULL;
	sift_f2_stage_end(st);
}

Relation
sift_f2_build_index(const SiftF2Build *bs)
{
	return bs->index;
}

const SiftF2Rel *
sift_f2_build_rel(const SiftF2Build *bs)
{
	return bs->f;
}

uint64
sift_f2_build_part_id(const SiftF2Build *bs, int range)
{
	return bs->splits[range].id;
}

Size
sift_f2_build_worker_budget(const SiftF2Build *bs)
{
	return (Size) bs->budget;
}

/* Each range has one writer. Finished parts pass directly to the leader's manifest edit. */
static void *
range_reserve(SiftF2Build *bs, dsa_area *dsa, void **local, dsa_pointer *dp, Size *cap, Size used, Size need)
{
	sift_phase_visit(sift_resource_id(col_build_stage, range_reserve_visits, count));
	if (need > *cap)
	{
		Size		bytes = sift_alloc_grow(*cap, need, "staged build output");

		if (dsa != NULL)
		{
			dsa_pointer next = dsa_allocate(dsa, bytes);

			if (*dp != InvalidDsaPointer)
			{
				memcpy(dsa_get_address(dsa, next), dsa_get_address(dsa, *dp), used);
				dsa_free(dsa, *dp);
			}
			*dp = next;
		}
		else
			*local = *local ? repalloc(*local, bytes) : MemoryContextAlloc(bs->cx, bytes);
		*cap = bytes;
	}
	return dsa ? dsa_get_address(dsa, *dp) : *local;
}

void
sift_f2_build_record_part(SiftF2Build *bs, int range, const SiftPartDesc *desc, const SiftPendDelRec *ended, int nended)
{
	SiftF2BuildRangeOut *out = &bs->range_out[range];
	dsa_area   *dsa = sift_f2_stage_dsa(bs->stage);

	if (bs->fuse != NULL)
		sift_f2_scope_fuse_part(bs->fuse, range, bs->splits[range].id, desc);
	if (nended > 0)
	{
		Size		used = (Size) out->ndels * sizeof(*ended);
		Size		bytes = (Size) nended * sizeof(*ended);
		SiftPendDelRec *dels = range_reserve(bs, dsa, &out->local_dels, &out->dels_dp, &out->dels_cap, used, used + bytes);

		memcpy(dels + out->ndels, ended, bytes);
		out->ndels += nended;
	}
	if (out->nparts == 0)
		out->desc = *desc;
	else
	{
		Size		used = (Size) out->nparts * sizeof(*desc);
		SiftPartDesc *parts = range_reserve(bs, dsa, &out->local_parts, &out->parts_dp, &out->parts_cap, used, used + sizeof(*desc));

		if (out->nparts == 1)
			parts[0] = out->desc;
		parts[out->nparts] = *desc;
	}
	out->nparts++;
	pg_write_barrier();
	out->has_part = true;
	SIFT_STAGE_COUNT(stream_parts_written);
	bs->parts_written++;
}

void
sift_f2_build_fuse_begin(SiftF2Build *bs)
{
	if (bs->index->rd_index != NULL && !bs->index->rd_index->indisvalid &&
		!sift_f2_scope_prebuildable(bs->index))
		return;
	if (bs->fuse == NULL && sift_f2_scoped(bs->index) && !IsBinaryUpgrade)
		bs->fuse = sift_f2_scope_fuse_begin(bs->heap, bs->index, bs->ranges, Max(bs->nparticipants, 1));
}

SiftF2ScopeFuse *
sift_f2_build_fuse_decide(SiftF2Build *bs, const SiftBuildSharedCodecs *sc, int nparticipants)
{
	if (bs->fuse != NULL && !sift_f2_scope_fuse_decide(bs->fuse, sc, nparticipants))
	{
		sift_f2_scope_fuse_end(bs->fuse);
		bs->fuse = NULL;
	}
	return bs->fuse;
}

void
sift_f2_build_fuse_attach(SiftF2Build *bs, void *at, FileSet *fs, int who)
{
	bs->fuse = sift_f2_scope_fuse_attach(bs->heap, bs->index, at, fs, who);
}

void
sift_f2_build_fuse_end(SiftF2Build *bs, bool leader, bool concurrent)
{
	if (bs->fuse == NULL)
		return;
	if (leader)
		bs->scopes_fused = sift_f2_scope_fuse_finish(bs->fuse, concurrent ? SIFT_SCOPEREF_PREBUILT : SIFT_SCOPEREF_ACTIVE);
	sift_f2_scope_fuse_end(bs->fuse);
	bs->fuse = NULL;
}

void
sift_f2_build_drop(SiftF2Build *bs, bool unwind)
{
	SiftF2ScopeFuse *fz = bs->fuse;
	SiftF2Stage *st = bs->stage;

	bs->fuse = NULL;
	bs->stage = NULL;
	if (fz != NULL)
		(unwind ? sift_f2_scope_fuse_abort : sift_f2_scope_fuse_end) (fz);
	(unwind ? sift_f2_stage_abort : sift_f2_stage_end) (st);
}

static const SiftPartDesc *
range_parts(SiftF2BuildRangeOut *out, dsa_area *dsa)
{
	if (out->nparts == 1)
		return &out->desc;
	return dsa ? dsa_get_address(dsa, out->parts_dp) : out->local_parts;
}

static void
range_free(SiftF2BuildRangeOut *out, dsa_area *dsa)
{
	if (out->parts_cap)
	{
		if (dsa)
			dsa_free(dsa, out->parts_dp);
		else
			pfree(out->local_parts);
	}
	if (out->dels_cap)
	{
		if (dsa)
			dsa_free(dsa, out->dels_dp);
		else
			pfree(out->local_dels);
	}
	*out = (SiftF2BuildRangeOut) {0};
}

void
sift_f2_build_abort_ranged(SiftF2Build *bs)
{
	dsa_area   *dsa;

	if (bs == NULL || bs->ranged_committed || bs->stage == NULL)
		return;
	dsa = sift_f2_stage_dsa(bs->stage);
	for (int r = 0; r < bs->ranges; r++)
	{
		SiftF2BuildRangeOut *out = &bs->range_out[r];

		if (out->has_part)
			sift_part_stream_release_parts(bs->index, bs->splits[r].id, range_parts(out, dsa), out->nparts);
		range_free(out, dsa);
	}
	bs->ranged_committed = true;
}

bool
sift_f2_build_commit_ranged(SiftF2Build *bs)
{
	SiftManifestEdit *edits;
	int			nedits = 0;
	dsa_area   *dsa;

	if (bs->stage == NULL)
		return false;
	dsa = sift_f2_stage_dsa(bs->stage);
	edits = palloc0((Size) bs->ranges * sizeof(SiftManifestEdit));
	for (int r = 0; r < bs->ranges; r++)
	{
		SiftF2BuildRangeOut *out = &bs->range_out[r];

		if (!out->has_part)
			continue;
		edits[nedits++] = (SiftManifestEdit) {
			.part_id = bs->splits[r].id,
			.key_lo = bs->splits[r].lo,
			.add_parts = range_parts(out, dsa),
			.nadd = out->nparts
		};
	}
	if (nedits > 0)
		sift_manifest_commit_many(bs->index, edits, nedits);
	bs->ranged_committed = true;
	pfree(edits);
	for (int r = 0; r < bs->ranges; r++)
	{
		SiftF2BuildRangeOut *out = &bs->range_out[r];

		if (out->ndels > 0)
		{
			SiftPendDelRec *recs = dsa ? dsa_get_address(dsa, out->dels_dp) : out->local_dels;

			sift_del_route(bs->index, bs->splits[r].id, bs->splits[r].lo, recs, out->ndels, &bs->f->spec);
		}
		range_free(out, dsa);
	}
	sift_col_shred_reset_keys(sift_col_rel(bs->index)->shred);
	return nedits > 0;
}
