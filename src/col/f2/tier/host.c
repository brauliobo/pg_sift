/*
 * col/f2/tier/host.c - a part in object storage as the readers of col/f2/part/format.c see it: its header image and its stream, and what a commit that changes the parts of a partition holds
 * and releases.
 */
#include "postgres.h"

#include "storage/lmgr.h"
#include "utils/rel.h"

#include "col/f2/del/delvec_delta.h"
#include "col/f2/part/idx.h"
#include "col/f2/tier/host.h"
#include "col/f2/part/format.h"
#include "core/damage.h"
#include "core/part_lock.h"

/* The backend and the cache of the policy that names the part, as the session has them now */
static SiftTierVia
via_of(Relation rel, uint32 policy_id, SiftTierPolicy *policy)
{
	sift_tier_policy_by_id(rel, policy_id, policy);
	return (SiftTierVia) {.be = sift_tier_backend(policy),.cache = sift_tier_cache(policy)};
}

void
sift_tier_host_open(Relation rel, const SiftPartDesc *d, char **image, uint32 *image_len, SiftTierRemote **remote)
{
	int			n;
	const SiftTierPartRef *refs = sift_tier_refs(rel, &n);
	const SiftTierPartRef *ref = refs != NULL ? sift_tier_refs_find(refs, n, d->part_gen) : NULL;
	SiftTierPolicy policy;
	SiftTierVia via;
	SiftTierErr err = {0};
	SiftTierStatus st;
	char		key[160];

	if (ref == NULL)
		SIFT_DAMAGE_DATA(rel, errmsg("sift index \"%s\": part %llu is in object storage and the tier directory has no ref for it", RelationGetRelationName(rel),
									 (unsigned long long) d->part_gen));
	via = via_of(rel, ref->policy_id, &policy);
	sift_tier_ref_key(key, sizeof(key), policy.scope_id, ref);
	st = sift_tier_remote_open(&via, key, ref, remote, &err);
	if (st != SIFT_TIER_OK)
		sift_tier_raise(st, &err, "cannot open a part in object storage");
	*image = (char *) (*remote)->image;
	*image_len = (*remote)->hdr.header_len;
}

void
sift_tier_host_prime(Relation rel, const SiftPartDesc *const *parts, int n)
{
	int			nrefs;
	const SiftTierPartRef *refs = sift_tier_refs(rel, &nrefs);
	SiftTierPartRef batch[SIFT_TIER_FETCH_BATCH];
	char		names[SIFT_TIER_FETCH_BATCH][160];
	const char *keys[SIFT_TIER_FETCH_BATCH];
	const SiftTierPartRef *selected[SIFT_TIER_FETCH_BATCH];

	SIFT_INVARIANT(n <= SIFT_TIER_FETCH_BATCH, "sift: %d parts to prime, at most %d", n, SIFT_TIER_FETCH_BATCH);
	for (int i = 0; i < n; i++)
	{
		selected[i] = sift_tier_refs_find(refs, nrefs, parts[i]->part_gen);
		if (selected[i] == NULL)
			SIFT_DAMAGE_DATA(rel, errmsg("sift index \"%s\": part %llu is in object storage and the tier directory has no ref for it",
										 RelationGetRelationName(rel), (unsigned long long) parts[i]->part_gen));
	}
	for (int i = 0; i < n; i++)
		if (selected[i] != NULL)
		{
			SiftTierPolicy policy;
			SiftTierVia via = via_of(rel, selected[i]->policy_id, &policy);
			SiftTierErr err = {0};
			SiftTierStatus st;
			int			count = 0;
			uint32		policy_id = selected[i]->policy_id;

			if (via.be->ops->get_batch == NULL)
				continue;
			for (int j = i; j < n; j++)
				if (selected[j] != NULL && selected[j]->policy_id == policy_id)
				{
					batch[count] = *selected[j];
					sift_tier_ref_key(names[count], sizeof(names[count]), policy.scope_id, &batch[count]);
					keys[count] = names[count];
					selected[j] = NULL;
					count++;
				}
			if (count > 1)
			{
				st = sift_tier_cache_prime(via.cache, via.be, keys, batch, count, &err);
				if (st != SIFT_TIER_OK)
					sift_tier_raise(st, &err, "cannot open parts in object storage");
			}
		}
}

void
sift_tier_host_read(Relation rel, SiftTierRemote *remote, uint64 off, uint64 len, void *dst)
{
	SiftTierPolicy policy;
	SiftTierVia via = via_of(rel, remote->ref.policy_id, &policy);
	SiftTierErr err = {0};
	SiftTierStatus st = sift_tier_remote_read(&via, remote, off, len, dst, &err);

	if (st != SIFT_TIER_OK)
		sift_tier_raise(st, &err, "cannot read a part in object storage");
}

void
sift_tier_host_read_ranges(Relation rel, SiftTierRemote *remote, const SiftByteRange *ranges, int n, char *dst_base)
{
	SiftTierPolicy policy;
	SiftTierVia via;
	SiftTierErr err = {0};
	SiftTierReadReq *reqs;
	SiftTierStatus st;

	if (n <= 0)
		return;
	if (n == 1)
	{
		sift_tier_host_read(rel, remote, ranges[0].off, ranges[0].len, dst_base + ranges[0].dst_off);
		return;
	}
	via = via_of(rel, remote->ref.policy_id, &policy);
	reqs = palloc((Size) n * sizeof(SiftTierReadReq));
	for (int i = 0; i < n; i++)
		reqs[i] = (SiftTierReadReq) {.off = ranges[i].off, .len = ranges[i].len, .dst = dst_base + ranges[i].dst_off};
	st = sift_tier_remote_read_ranges(&via, remote, reqs, n, &err);
	pfree(reqs);
	if (st != SIFT_TIER_OK)
		sift_tier_raise(st, &err, "cannot read ranges of a part in object storage");
}

bool
sift_tier_lock_compaction(Relation rel, uint64 part_id)
{
	return ConditionalLockPage(rel, SIFT_COMPACT_LOCK_BLKNO(part_id), ExclusiveLock);
}

void
sift_tier_unlock_compaction(Relation rel, uint64 part_id)
{
	UnlockPage(rel, SIFT_COMPACT_LOCK_BLKNO(part_id), ExclusiveLock);
}

void
sift_tier_lock_part(Relation rel, uint64 part_id)
{
	LockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
}

void
sift_tier_unlock_part(Relation rel, uint64 part_id)
{
	UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
}

static SiftExtent *
extents_add(SiftExtent *v, int *n, int *cap, SiftExtent e)
{
	if (*n == *cap)
	{
		*cap = *cap == 0 ? 16 : *cap * 2;
		v = v == NULL ? palloc(*cap * sizeof(SiftExtent)) : repalloc(v, *cap * sizeof(SiftExtent));
	}
	v[(*n)++] = e;
	return v;
}

static int
ref_by_gen(const void *a, const void *b)
{
	uint64		x = ((const SiftPartRef *) a)->part_gen,
				y = ((const SiftPartRef *) b)->part_gen;

	return x < y ? -1 : x > y;
}

static int
blk_cmp(const void *a, const void *b)
{
	BlockNumber x = *(const BlockNumber *) a,
				y = *(const BlockNumber *) b;

	return x < y ? -1 : x > y;
}

/* The packed pages the dropped parts are slots of that no part which stays is a slot of: each once, the manifest read once for all */
static SiftExtent *
packed_pages_add(Relation rel, uint64 part_id, const SiftPartGenIndex *by_gen, const uint64 *gens, int ngens, SiftExtent *v, int *n, int *cap)
{
	SiftPartRef *leaving = palloc(Max(ngens, 1) * sizeof(SiftPartRef));
	BlockNumber *pages = palloc(Max(ngens, 1) * sizeof(BlockNumber));
	int			nleaving = 0;
	SiftLivePackedSet live;

	for (int i = 0; i < ngens; i++)
	{
		const SiftPartDesc *d = sift_part_gen_idx_find(by_gen, gens[i]);

		if (d != NULL && (d->flags & SIFT_PART_FLAG_PACKED_SLOT))
		{
			pages[nleaving] = d->header_blk;
			leaving[nleaving++] = (SiftPartRef) {(uint32) part_id, d->part_gen};
		}
	}
	if (nleaving > 0)
	{
		qsort(leaving, nleaving, sizeof(SiftPartRef), ref_by_gen);
		qsort(pages, nleaving, sizeof(BlockNumber), blk_cmp);
		sift_live_packed_set_build(rel, &live);
		for (int i = 0; i < nleaving; i++)
			if ((i == 0 || pages[i] != pages[i - 1]) && sift_packed_unreferenced_in(rel, pages[i], leaving, nleaving, &live))
				v = extents_add(v, n, cap, (SiftExtent) {pages[i], 1});
		sift_live_packed_set_free(&live);
	}
	pfree(pages);
	pfree(leaving);
	return v;
}

int
sift_tier_release_extents(Relation rel, uint64 part_id, const SiftPartDesc *parts, int nparts, const uint64 *gens, int ngens, bool dropped, SiftExtent **out)
{
	SiftExtent *v = NULL;
	int			n = 0,
				cap = 0;
	SiftPartGenIndex by_gen;

	sift_part_gen_idx_init(&by_gen, parts, nparts);
	for (int i = 0; i < ngens; i++)
	{
		const SiftPartDesc *d = sift_part_gen_idx_find(&by_gen, gens[i]);

		if (d == NULL)
			continue;
		if (!(d->ext_flags & SIFT_PART_EXT_REMOTE) && !(d->flags & SIFT_PART_FLAG_PACKED_SLOT))
		{
			int			nb;
			SiftExtent *blocks = sift_part_blocks(sift_part_open_desc(rel, d, (uint32) part_id), &nb);

			for (int k = 0; k < nb; k++)
				v = extents_add(v, &n, &cap, blocks[k]);
		}
		if (dropped)
			sift_dv_extents_push(rel, d, &v, &n, &cap);
	}
	if (dropped)
		v = packed_pages_add(rel, part_id, &by_gen, gens, ngens, v, &n, &cap);
	sift_part_gen_idx_free(&by_gen);
	*out = v;
	return n;
}
