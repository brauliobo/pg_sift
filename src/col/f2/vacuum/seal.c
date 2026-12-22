/*
 * col/f2/vacuum/seal.c - the sealing of the parts of a sift_col index whose inserters all settled, and the settling of their due deletion vectors, in one manifest commit a partition.
 */
#include "postgres.h"

#include "commands/vacuum.h"
#include "utils/rel.h"

#include "col/f2/part/vis.h"
#include "col/f2/vacuum/int.h"
#include "col/f2/vacuum/run.h"
#include "core/horizon.h"
#include "core/u64set.h"

/*
 * Whether a part of the list may be sealed or have its DV settled, read without the partition lock (which only the partitions that have one take): the parts whose inserters all
 * committed are noted in sealable, which the caller frees
 */
static bool
has_unsealed(Relation rel, const SiftPartitionEntry *e, SiftXidHorizonCache *hc, SiftVacSealable **sealable, int *nsealable, bool *all_settled)
{
	int			np;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);
	bool		dv_due = false;

	*sealable = palloc(Max(np, 1) * sizeof(SiftVacSealable));
	*nsealable = 0;
	for (int p = 0; p < np; p++)
	{
		SiftPartDesc d = parts[p];

		if (d.dv_blk != InvalidBlockNumber)
			*all_settled = false;
		if (sift_part_try_seal(rel, (uint32) e->part_id, &d, hc))
		{
			*all_settled = false;
			(*sealable)[(*nsealable)++] = (SiftVacSealable) {.part_gen = d.part_gen,.header_blk = d.header_blk};
		}
		else
		{
			if (!(d.flags & SIFT_PART_FLAG_ALL_VISIBLE))
				*all_settled = false;
			if (!dv_due && d.dv_blk != InvalidBlockNumber && !(d.flags & SIFT_PART_FLAG_DV_SETTLED))
			{
				(void) sift_dv_refresh_desc(rel, &d);
				dv_due = sift_dv_settle_due(&d, hc->horizon);
			}
		}
	}
	pfree(parts);
	return dv_due || *nsealable > 0;
}

static bool
noted_sealable(const SiftVacSealable *sealable, int n, const SiftPartDesc *d)
{
	for (int k = 0; k < n; k++)
		if (sealable[k].part_gen == d->part_gen && sealable[k].header_blk == d->header_blk)
			return true;
	return false;
}

/*
 * Under the partition lock, settles the due DVs of the partition and seals the parts (either checking seal_hc directly, or accepting the parts already verified in prechecked) in one manifest commit.
 * When !all, only gens[0..ngens) are inspected (an empty selection is a no-op even when gens == NULL).
 */
void
sift_f2_vac_settle_or_seal_parts(Relation rel, const SiftPartitionEntry *cand,
								 bool all, const uint64 *gens, int ngens, bool settle_dv,
								 FullTransactionId dv_horizon, SiftXidHorizonCache *seal_hc,
								 const SiftVacSealable *prechecked, int nprechecked)
{
	SiftPartitionEntry e;
	SiftU64Set	want;
	int			np,
				nupdate = 0,
				nrelease = 0;
	SiftPartDesc *parts,
			   *update,
			   *expect;
	SiftExtent *release = NULL;

	if (!all && ngens == 0)
		return;
	sift_part_lock_acquire(rel, cand->part_id, SIFT_PART_CHANGE, ExclusiveLock, false);
	if (sift_manifest_find_entry(rel, cand->part_id, cand->key_lo, &e))
	{
		parts = sift_manifest_read_parts(rel, &e, &np);
		update = palloc(Max(!all ? ngens : np, 1) * sizeof(SiftPartDesc));
		expect = palloc(Max(!all ? ngens : np, 1) * sizeof(SiftPartDesc));
		if (!all)
		{
			sift_u64set_init(&want, ngens);
			for (int i = 0; i < ngens; i++)
				(void) sift_u64set_add(&want, gens[i]);
		}
		for (int p = 0; p < np; p++)
		{
			SiftPartDesc d = parts[p];
			bool		changed = false;

			if (!all && !sift_u64set_has(&want, d.part_gen))
				continue;
			if (settle_dv && d.dv_blk != InvalidBlockNumber)
			{
				SiftPartDesc cur = d;

				(void) sift_dv_refresh_desc(rel, &cur);
				if (sift_dv_settle_due(&cur, dv_horizon))
				{
					d = cur;
					sift_dv_settle_part(rel, (uint32) e.part_id, &d, dv_horizon, &release, &nrelease);
					changed = true;
				}
			}
			if (seal_hc != NULL)
			{
				if (sift_part_try_seal(rel, (uint32) e.part_id, &d, seal_hc))
					changed = true;
			}
			else if (prechecked != NULL && sift_part_seal_due(&d, dv_horizon) && noted_sealable(prechecked, nprechecked, &d))
			{
				d.flags |= SIFT_PART_FLAG_ALL_VISIBLE;
				changed = true;
			}
			if (changed)
			{
				expect[nupdate] = parts[p];
				update[nupdate++] = d;
			}
		}
		if (nupdate > 0)
			sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = e.part_id,.key_lo = e.key_lo,.update_parts = update,.expect_parts = expect,.nupdate = nupdate,.release = release,.nrelease = nrelease});
		if (!all)
			sift_u64set_free(&want);
		pfree(parts);
		pfree(update);
		pfree(expect);
		if (release != NULL)
			pfree(release);
	}
	sift_part_lock_release(rel, cand->part_id, SIFT_PART_CHANGE, ExclusiveLock);
}

static bool
seal_partition(Relation rel, const SiftPartitionEntry *entry, SiftXidHorizonCache *hc)
{
	SiftVacSealable *sealable;
	int			nsealable;
	bool		all_settled = true;

	sift_vacuum_delay_point();
	if (has_unsealed(rel, entry, hc, &sealable, &nsealable, &all_settled))
		sift_f2_vac_settle_or_seal_parts(rel, entry, true, NULL, 0, true, hc->horizon, NULL, sealable, nsealable);
	pfree(sealable);
	sift_f2_pace_pay();
	return all_settled;
}

/*
 * Seals the parts of target (NULL: of every partition) whose inserters or deleters have all settled past horizon; the manifest and the parts are read under the read guard of a
 * VACUUM, so no compaction frees the extents of the parts read. When settled_version is non-NULL and target is NULL, stores the manifest version if every part in every partition was
 * already ALL_VISIBLE with no deletion vector and the manifest version did not change during the pass (0 otherwise).
 */
void
sift_f2_vac_seal_parts(Relation rel, FullTransactionId horizon, const SiftPartitionEntry *target, uint64 *settled_version)
{
	if (settled_version != NULL)
		*settled_version = 0;
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftXidHorizonCache hc;
		SiftPartitionEntry fresh;

		sift_xid_horizon_init(&hc, horizon);
		if (target == NULL)
		{
			SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
			bool		all_settled = true;

			for (int i = 0; i < mr.n; i++)
			{
				if (sift_maint_step_spent(sift_f2_step_budget()))
				{
					all_settled = false;
					break;
				}
				all_settled &= seal_partition(rel, &mr.entries[i], &hc);
			}
			if (all_settled && settled_version != NULL)
			{
				uint64		cur_ver = sift_col_meta_read(rel).manifest_version;

				if (cur_ver == mr.version)
					*settled_version = cur_ver;
			}
			pfree(mr.entries);
		}
		else if (!sift_maint_step_spent(sift_f2_step_budget()) && sift_manifest_find_entry(rel, target->part_id, target->key_lo, &fresh))
			(void) seal_partition(rel, &fresh, &hc);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
}
