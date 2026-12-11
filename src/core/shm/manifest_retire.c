/*
 * core/shm/manifest_retire.c - the retirement of the snapshots of the registry of the manifests (core/shm/manifest.h): a snapshot a writer replaced waits in a
 * retire shard until no backend reads in an epoch that may still see it, then its area memory is freed.
 */
#include "postgres.h"

#include "core/shm/manifest_int.h"

#define RECLAIM_BATCH	64

static inline uint32
pub_retire_shard_of(dsa_pointer dp)
{
	return (uint32) (((dp >> 6) ^ (dp >> 16)) & (SIFT_SHM_RETIRE_SHARDS - 1));
}

static int
reclaim_unlink(Table *t, SiftRetireShard *rs, dsa_area *a, bool everything, dsa_pointer *batch)
{
	uint64		oldest = everything ? UINT64_MAX : sift_shm_oldest_epoch(t);
	dsa_pointer *link = &rs->head,
				prev = InvalidDsaPointer;
	int			n = 0;

	while (*link != InvalidDsaPointer && n < RECLAIM_BATCH)
	{
		SiftShmManifestSnap *snap = dsa_get_address(a, *link);

		if (!everything && snap->retire_epoch >= oldest)
			break;
		if (everything || pg_atomic_read_u32(&snap->refcount) == 0)
		{
			batch[n++] = *link;
			if ((*link = snap->retire_next) == InvalidDsaPointer)
				rs->tail = prev;
		}
		else
		{
			prev = *link;
			link = &snap->retire_next;
		}
	}
	if (n > 0)
		pg_atomic_fetch_sub_u32(&rs->count, (uint32) n);
	return n;
}

static Size
reclaim_free(dsa_area *a, const dsa_pointer *batch, int n)
{
	Size		freed = 0;

	for (int i = 0; i < n; i++)
	{
		SiftShmManifestSnap *snap = dsa_get_address(a, batch[i]);

		freed += snap->base_bytes;
		sift_shm_snap_free(a, snap);
	}
	return freed;
}

Size
sift_shm_reclaim_shard(Table *t, dsa_area *a, uint32 sh, bool everything, bool conditional)
{
	SiftRetireShard *rs = &t->retire[sh];
	dsa_pointer batch[RECLAIM_BATCH];
	Size		freed = 0;
	int			n;

	if (!everything && pg_atomic_read_u32(&rs->count) == 0)
		return 0;
	do
	{
		if (conditional)
		{
			if (!LWLockConditionalAcquire(&rs->lock, LW_EXCLUSIVE))
				return freed;
		}
		else
			LWLockAcquire(&rs->lock, LW_EXCLUSIVE);
		n = reclaim_unlink(t, rs, a, everything, batch);
		LWLockRelease(&rs->lock);
		freed += reclaim_free(a, batch, n);
	} while (n == RECLAIM_BATCH);
	return freed;
}

Size
sift_shm_reclaim_now(Table *t, dsa_area *a, bool everything)
{
	Size		freed = 0;

	for (uint32 sh = 0; sh < SIFT_SHM_RETIRE_SHARDS; sh++)
		freed += sift_shm_reclaim_shard(t, a, sh, everything, false);
	return freed;
}

Size
sift_shm_snap_retire(Table *t, dsa_area *a, dsa_pointer dp)
{
	SiftShmManifestSnap *snap = dsa_get_address(a, dp);
	uint32		sh = pub_retire_shard_of(dp);
	SiftRetireShard *rs = &t->retire[sh];
	dsa_pointer batch[RECLAIM_BATCH];
	Size		freed;
	int			n;

	pg_atomic_write_u32(&snap->retired, 1);
	pg_memory_barrier();
	LWLockAcquire(&rs->lock, LW_EXCLUSIVE);
	snap->retire_epoch = pg_atomic_fetch_add_u64(&t->global_epoch, 1);
	snap->retire_next = InvalidDsaPointer;
	if (rs->tail == InvalidDsaPointer)
		rs->head = dp;
	else
		((SiftShmManifestSnap *) dsa_get_address(a, rs->tail))->retire_next = dp;
	rs->tail = dp;
	pg_atomic_fetch_add_u32(&rs->count, 1);
	pg_atomic_sub_fetch_u32(&snap->refcount, 1);
	n = reclaim_unlink(t, rs, a, false, batch);
	LWLockRelease(&rs->lock);
	freed = reclaim_free(a, batch, n);
	if (n == RECLAIM_BATCH)
		freed += sift_shm_reclaim_shard(t, a, sh, false, false);
	if (n > 0)
		for (uint32 k = 0; k < SIFT_SHM_RETIRE_SHARDS; k++)
			if (k != sh && pg_atomic_read_u32(&t->retire[k].count) > 0)
				freed += sift_shm_reclaim_shard(t, a, k, false, true);
	return freed;
}
