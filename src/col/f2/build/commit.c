/*
 * col/f2/build/commit.c - build state accessors, ranged part recording, and
 * single batched manifest commit for streaming F2 builds.
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "miscadmin.h"

#include "col/f2/build/int.h"
#include "col/f2/build/p1_summary.h"
#include "col/f2/compact/epoch.h"
#include "col/f2/part/format.h"
#include "col/f2/scope/scope.h"
#include "col/f2/build/stream_write.h"
#include "col/f2/del/delete.h"
#include "col/f2/store/store.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/manifest/manifest.h"

int
sift_f2_build_ranges(const SiftF2Build *bs, const SiftF2BuildRange **ranges)
{
	*ranges = bs->splits;
	return bs->ranges;
}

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

double
sift_f2_build_est_comp_bytes(const SiftF2Build *bs)
{
	return bs->est_comp_bytes;
}

void
sift_f2_build_refresh_budget(SiftF2Build *bs, int nparticipants, bool is_unique)
{
	bs->nparticipants = nparticipants;
	bs->budget = sift_f2_build_budget(nparticipants, is_unique ? 2 : 1);
}

void
sift_f2_build_stage_begin(SiftF2Build *bs, bool parallel, bool direct_spill, Size est_worker_stage_bytes,
						  int worker_id, int nparticipants,
						  dsa_area *dsa, SharedFileSet *fileset, SiftF2StageWorkerSlot *slots,
						  pg_atomic_uint64 *shared_pool_used
#ifdef SIFT_TESTING
						  ,SiftF2StageStats *stats
#endif
)
{
	MemoryContext old = MemoryContextSwitchTo(bs->cx);

	bs->stage = sift_f2_stage_begin(bs->f, bs->splits, bs->ranges, bs->budget, parallel,
									direct_spill, est_worker_stage_bytes,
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
sift_f2_build_stage_merge(SiftF2Build *bs, pg_atomic_uint32 *next_part)
{
	if (bs->stage == NULL)
		return;
	if (next_part != NULL)
		sift_f2_stage_merge_parallel(bs->stage, bs, next_part);
	else
		sift_f2_stage_merge_serial(bs->stage, bs);
	if (bs->fuse != NULL)
		sift_f2_scope_fuse_flush(bs->fuse);
}

void
sift_f2_build_stage_end(SiftF2Build *bs)
{
	if (bs->stage != NULL)
	{
		sift_f2_stage_end(bs->stage);
		bs->stage = NULL;
	}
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

void
sift_f2_build_record_parts(SiftF2Build *bs, int range, const SiftPartDesc *descs, int nparts,
						   const SiftPendDelRec *ended, int nended)
{
	if (nparts <= 0)
		return;
	if (bs->range_out != NULL)
	{
		SiftF2BuildRangeOut *out = &bs->range_out[range];
		dsa_area   *dsa = bs->stage != NULL ? sift_f2_stage_dsa(bs->stage) : NULL;

		out->nparts = nparts;
		if (nparts == 1)
		{
			out->desc = descs[0];
			out->parts_dp = InvalidDsaPointer;
		}
		else
		{
			dsa_pointer dp = dsa_allocate(dsa, (Size) nparts * sizeof(SiftPartDesc));

			memcpy(dsa_get_address(dsa, dp), descs, (Size) nparts * sizeof(SiftPartDesc));
			out->parts_dp = dp;
		}
		if (nended > 0 && dsa != NULL)
		{
			dsa_pointer dp = dsa_allocate(dsa, (Size) nended * sizeof(SiftPendDelRec));

			memcpy(dsa_get_address(dsa, dp), ended, (Size) nended * sizeof(SiftPendDelRec));
			out->dels_dp = dp;
			out->ndels = nended;
		}
		else
		{
			out->dels_dp = InvalidDsaPointer;
			out->ndels = 0;
		}
		pg_write_barrier();
		out->has_part = true;
	}
	else
	{
		MemoryContext old = MemoryContextSwitchTo(bs->cx);

		if (bs->ranged_parts == NULL)
		{
			bs->ranged_parts = palloc0((Size) bs->ranges * sizeof(SiftPartDesc));
			bs->ranged_multi = palloc0((Size) bs->ranges * sizeof(SiftPartDesc *));
			bs->ranged_nparts = palloc0((Size) bs->ranges * sizeof(int));
			bs->ranged_has_part = palloc0((Size) bs->ranges * sizeof(bool));
			bs->ranged_dels = palloc0((Size) bs->ranges * sizeof(SiftPendDelRec *));
			bs->ranged_ndels = palloc0((Size) bs->ranges * sizeof(int));
		}
		bs->ranged_nparts[range] = nparts;
		if (nparts == 1)
			bs->ranged_parts[range] = descs[0];
		else
		{
			bs->ranged_multi[range] = palloc((Size) nparts * sizeof(SiftPartDesc));
			memcpy(bs->ranged_multi[range], descs, (Size) nparts * sizeof(SiftPartDesc));
		}
		bs->ranged_has_part[range] = true;
		if (nended > 0)
		{
			bs->ranged_dels[range] = palloc((Size) nended * sizeof(SiftPendDelRec));
			memcpy(bs->ranged_dels[range], ended, (Size) nended * sizeof(SiftPendDelRec));
			bs->ranged_ndels[range] = nended;
		}
		MemoryContextSwitchTo(old);
	}
	bs->parts_written += nparts;
	if (bs->fuse != NULL)
		for (int i = 0; i < nparts; i++)
			sift_f2_scope_fuse_part(bs->fuse, range, bs->splits[range].id, &descs[i]);
}

void
sift_f2_build_record_part(SiftF2Build *bs, int range, const SiftPartDesc *desc,
						  const SiftPendDelRec *ended, int nended)
{
	sift_f2_build_record_parts(bs, range, desc, 1, ended, nended);
}

void
sift_f2_build_fuse_begin(SiftF2Build *bs)
{
	SiftCompactCut cut = sift_f2_rel_cut(bs->f);

	if (cut.epoch_kind != SIFT_EPOCH_NONE && sift_epoch_cut_splits(&cut, &bs->f->spec))
		return;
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

bool
sift_f2_build_scopes_fused(const SiftF2Build *bs)
{
	return bs->scopes_fused;
}

static void
release_uncommitted_parts(Relation rel, uint64 part_id, const SiftPartDesc *descs, int nparts)
{
	for (int i = 0; i < nparts; i++)
	{
		MemoryContext volatile old = CurrentMemoryContext;

		if (descs[i].header_blk == InvalidBlockNumber)
			continue;
		PG_TRY();
		{
			int			nb = 0;
			SiftPart   *part = sift_part_open(rel, descs[i].header_blk, descs[i].part_gen, (uint32) part_id);
			SiftExtent *blocks = sift_part_blocks(part, &nb);

			if (nb > 0)
				sift_fsm_release(rel, blocks, nb, InvalidFullTransactionId);
			pfree(blocks);
		}
		PG_CATCH();
		{
			MemoryContextSwitchTo(old);
			FlushErrorState();
		}
		PG_END_TRY();
	}
}

void
sift_f2_build_abort_ranged(SiftF2Build *bs)
{
	dsa_area   *dsa;

	if (bs == NULL || bs->ranged_committed || bs->ranges <= 1)
		return;
	dsa = bs->stage != NULL ? sift_f2_stage_dsa(bs->stage) : NULL;
	for (int r = 0; r < bs->ranges; r++)
	{
		if (bs->range_out != NULL)
		{
			SiftF2BuildRangeOut *out = &bs->range_out[r];

			if (!out->has_part)
				continue;
			if (out->nparts > 1 && out->parts_dp != InvalidDsaPointer && dsa != NULL)
			{
				const SiftPartDesc *descs = dsa_get_address(dsa, out->parts_dp);

				release_uncommitted_parts(bs->index, bs->splits[r].id, descs, out->nparts);
				dsa_free(dsa, out->parts_dp);
				out->parts_dp = InvalidDsaPointer;
			}
			else if (out->nparts >= 1)
				release_uncommitted_parts(bs->index, bs->splits[r].id, &out->desc, 1);
			if (out->dels_dp != InvalidDsaPointer && dsa != NULL)
			{
				dsa_free(dsa, out->dels_dp);
				out->dels_dp = InvalidDsaPointer;
			}
			out->has_part = false;
			out->nparts = 0;
		}
		else if (bs->ranged_has_part != NULL && bs->ranged_has_part[r])
		{
			int			np = bs->ranged_nparts[r];

			if (np > 1 && bs->ranged_multi[r] != NULL)
			{
				release_uncommitted_parts(bs->index, bs->splits[r].id, bs->ranged_multi[r], np);
				pfree(bs->ranged_multi[r]);
				bs->ranged_multi[r] = NULL;
			}
			else if (np >= 1)
				release_uncommitted_parts(bs->index, bs->splits[r].id, &bs->ranged_parts[r], 1);
			bs->ranged_has_part[r] = false;
			bs->ranged_nparts[r] = 0;
		}
	}
	bs->ranged_committed = true;
}

bool
sift_f2_build_commit_ranged(SiftF2Build *bs)
{
	SiftManifestEdit *edits;
	int			nedits = 0;
	dsa_area   *dsa = bs->stage != NULL ? sift_f2_stage_dsa(bs->stage) : NULL;

	if (bs->ranges <= 1)
		return false;
	edits = palloc0((Size) bs->ranges * sizeof(SiftManifestEdit));
	for (int r = 0; r < bs->ranges; r++)
	{
		bool		has_part = bs->range_out != NULL ? bs->range_out[r].has_part
			: (bs->ranged_has_part != NULL && bs->ranged_has_part[r]);
		const SiftPartDesc *descs;
		int			nparts;

		if (!has_part)
			continue;
		if (bs->range_out != NULL)
		{
			nparts = bs->range_out[r].nparts > 0 ? bs->range_out[r].nparts : 1;
			descs = (nparts > 1 && bs->range_out[r].parts_dp != InvalidDsaPointer)
				? (const SiftPartDesc *) dsa_get_address(dsa, bs->range_out[r].parts_dp)
				: &bs->range_out[r].desc;
		}
		else
		{
			nparts = bs->ranged_nparts[r] > 0 ? bs->ranged_nparts[r] : 1;
			descs = nparts > 1 ? bs->ranged_multi[r] : &bs->ranged_parts[r];
		}
		edits[nedits++] = (SiftManifestEdit) {
			.part_id = bs->splits[r].id,
			.key_lo = bs->splits[r].lo,
			.add_parts = descs,
			.nadd = nparts
		};
	}
	if (nedits > 0)
		sift_manifest_commit_many(bs->index, edits, nedits);
	bs->ranged_committed = true;
	pfree(edits);
	for (int r = 0; r < bs->ranges; r++)
	{
		if (bs->range_out != NULL)
		{
			if (bs->range_out[r].parts_dp != InvalidDsaPointer && dsa != NULL)
			{
				dsa_free(dsa, bs->range_out[r].parts_dp);
				bs->range_out[r].parts_dp = InvalidDsaPointer;
			}
			if (bs->range_out[r].ndels > 0 && bs->range_out[r].dels_dp != InvalidDsaPointer)
			{
				SiftPendDelRec *recs = dsa != NULL ? dsa_get_address(dsa, bs->range_out[r].dels_dp) : NULL;

				if (recs != NULL)
				{
					sift_del_route(bs->index, bs->splits[r].id, bs->splits[r].lo, recs, bs->range_out[r].ndels, &bs->f->spec);
					dsa_free(dsa, bs->range_out[r].dels_dp);
					bs->range_out[r].dels_dp = InvalidDsaPointer;
				}
			}
		}
		else
		{
			if (bs->ranged_multi != NULL && bs->ranged_multi[r] != NULL)
			{
				pfree(bs->ranged_multi[r]);
				bs->ranged_multi[r] = NULL;
			}
			if (bs->ranged_dels != NULL && bs->ranged_ndels[r] > 0)
			{
				sift_del_route(bs->index, bs->splits[r].id, bs->splits[r].lo,
							   bs->ranged_dels[r], bs->ranged_ndels[r], &bs->f->spec);
				pfree(bs->ranged_dels[r]);
				bs->ranged_dels[r] = NULL;
				bs->ranged_ndels[r] = 0;
			}
		}
	}
	sift_col_shred_reset_keys(sift_col_rel(bs->index)->shred);
	return nedits > 0;
}
