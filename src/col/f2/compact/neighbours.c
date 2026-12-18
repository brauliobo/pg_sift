/*
 * col/f2/compact/neighbours.c - the merge of neighbouring partitions that compaction and VACUUM left small (compact.h).
 */
#include "core/host.h"

#include "miscadmin.h"
#include "storage/lmgr.h"

#include "core/derived.h"
#include "col/f2/compact/compact.h"
#include "core/compat.h"
#include "core/horizon.h"
#include "core/maint/sched.h"

static bool
partition_idle(const SiftPartitionEntry *e)
{
	if (sift_partentry_is_tail_backed(e))
		return sift_partentry_disk_tail_blk(e) == InvalidBlockNumber;
	return e->l0_slab_blk == InvalidBlockNumber && e->pend_del_blk == InvalidBlockNumber && (e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0;
}

static bool
can_join(const SiftPartitionEntry *a, const SiftPartitionEntry *b)
{
	return partition_idle(a) && partition_idle(b) && a->total_bytes + b->total_bytes < SIFT_PARTITION_MERGE_BYTES &&
		memcmp(a->key_hi, b->key_lo, SIFT_BOUND_BYTES) == 0;
}

static int
first_pair(const SiftManifestRead *mr)
{
	for (int i = 0; i + 1 < mr->n; i++)
		if (can_join(&mr->entries[i], &mr->entries[i + 1]))
			return i;
	return -1;
}

bool
sift_compact_neighbours_due(const SiftManifestRead *mr)
{
	return first_pair(mr) >= 0;
}

bool
sift_compact_merge_due(Relation rel, const SiftPartitionEntry *e)
{
	SiftPartitionEntry neighbour;
	uint8		left[SIFT_BOUND_BYTES];

	if (!partition_idle(e) || e->total_bytes >= SIFT_PARTITION_MERGE_BYTES)
		return false;
	if (e->key_hi[0] != 0)
	{
		sift_manifest_find_key(rel, e->key_hi, &neighbour);
		if (can_join(e, &neighbour))
			return true;
	}
	if (e->key_lo[0] == 0)
		return false;
	memcpy(left, e->key_lo, sizeof(left));
	for (int i = sizeof(left) - 1; i >= 0; i--)
		if (left[i]-- != 0)
			break;
	sift_manifest_find_key(rel, left, &neighbour);
	return can_join(&neighbour, e);
}

/* The entry of a partition as it is now, in place of the one a read of the manifest gave: only the fields a flush changes differ, the partitions themselves cannot move under the lock of the splits */
static bool
refresh_entry(Relation rel, SiftPartitionEntry *e)
{
	return sift_manifest_find_entry(rel, e->part_id, e->key_lo, e);
}

static int
merge_pairs(Relation rel, SiftManifestRead *mr, int i)
{
	int		   *next = palloc(mr->n * sizeof(int));
	int			merged = 0;

	for (int k = i; k < mr->n; k++)
		next[k] = k + 1 < mr->n ? k + 1 : -1;
	while (next[i] >= 0 && !sift_maint_step_spent(sift_f2_step_budget()))
	{
		SiftPartitionEntry *a = &mr->entries[i],
				   *b = &mr->entries[next[i]];
		bool		join;

		CHECK_FOR_INTERRUPTS();
		sift_maint_stage(SIFT_PHASE_MERGE_NEIGHBOURS, i, mr->n);
		sift_maint_stage(SIFT_PHASE_MERGE_NEIGHBOURS, i, mr->n);
		if (!can_join(a, b))
		{
			i = next[i];
			continue;
		}
		sift_manifest_lock_pair(rel, a->part_id, b->part_id, true);
		join = refresh_entry(rel, a) && refresh_entry(rel, b) &&
			memcmp(a->key_hi, b->key_lo, SIFT_BOUND_BYTES) == 0 && can_join(a, b);
		if (join)
			sift_manifest_merge(rel, a->part_id, a->key_lo, b->part_id, b->key_lo);
		sift_manifest_lock_pair(rel, a->part_id, b->part_id, false);
		if (join)
		{
			sift_derived_request_for_base(rel);
			merged++;
			a->total_bytes += b->total_bytes;
			memcpy(a->key_hi, b->key_hi, SIFT_BOUND_BYTES);
			next[i] = next[next[i]];
		}
		else
			i = next[i];
	}
	pfree(next);
	return merged;
}

/*
 * A transaction that holds a partition for its rows (table/f2/lock/esc.h) holds the split lock shared: the merge yields to it and comes again with the next pass. The manifest is read
 * once to find candidates, and their adjacency is verified under the split lock: the pair at the cursor judged by its entries as they are under the locks of both partitions
 * (a writer that puts rows in either commits under one of them), and a merged partition is judged again against the one after it (the one before it was judged against its smaller self and
 * did not join, so it does not join the larger).
 */
int
sift_compact_merge_neighbours(Relation rel)
{
	int			merged = 0;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
		int			first = first_pair(&mr);

		if (first >= 0 && ConditionalLockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock))
		{
			merged = merge_pairs(rel, &mr, first);
			UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock);
		}
		pfree(mr.entries);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	return merged;
}
