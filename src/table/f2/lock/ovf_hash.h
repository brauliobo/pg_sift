/*
 * table/f2/lock/ovf_hash.h - OvfRoot directory and open-addressing hash helpers for table/f2/lock/ovf.c.
 */
#ifndef SIFT_TBL_F2_LOCK_OVF_HASH_H
#define SIFT_TBL_F2_LOCK_OVF_HASH_H

#include "postgres.h"

#include "core/host.h"
#include "table/f2/lock/ovf.h"

#define OVF_ROOT_MAGIC			0x524C4F56U
#define OVF_HPAGE_SHIFT			11
#define OVF_HPAGE_CAP			(1U << OVF_HPAGE_SHIFT)
#define OVF_HPAGE_MASK			(OVF_HPAGE_CAP - 1)
#define OVF_DIR_CAP				1024U
#define OVF_ROOT_HASH_PAGES		512U
#define OVF_ROOT_INLINE_CHUNKS	256U
#define OVF_ROOT_DIR_PAGES		248U

#ifdef SIFT_TESTING
static uint32 ovf_test_max_dir_pages = OVF_ROOT_DIR_PAGES;
static uint32 ovf_test_max_hash_pages = OVF_ROOT_HASH_PAGES;
#define OVF_CUR_DIR_PAGES		ovf_test_max_dir_pages
#define OVF_CUR_HASH_PAGES		ovf_test_max_hash_pages
#else
#define OVF_CUR_DIR_PAGES		OVF_ROOT_DIR_PAGES
#define OVF_CUR_HASH_PAGES		OVF_ROOT_HASH_PAGES
#endif

/* Occupied hash slot: (chunk_id << 14) | (tag << 6) | (entry_idx + 1). Low 6 bits are 1..63, never 0. */
#define OVF_SLOT_EMPTY			0U
#define OVF_SLOT_TOMB			64U
#define OVF_SLOT_PACK(cid, tg, idx)	(((uint32) (cid) << 14) | ((uint32) (tg) << 6) | (uint32) ((idx) + 1))
#define OVF_SLOT_CID(s)			((s) >> 14)
#define OVF_SLOT_TAG(s)			(((s) >> 6) & 0xFFU)
#define OVF_SLOT_IDX(s)			(((s) & 0x3FU) - 1U)

typedef struct OvfHashPage
{
	uint32		slots[OVF_HPAGE_CAP];
} OvfHashPage;

typedef struct OvfChunkDirPage
{
	dsa_pointer chunks[OVF_DIR_CAP];
} OvfChunkDirPage;

typedef struct OvfRoot
{
	dsa_pointer free_next;		/* offset 0: matches SiftRowLockChunk.next for emptied list */
	uint32		magic;			/* offset 8: OVF_ROOT_MAGIC (> SIFT_ROWLOCK_CHUNK_ENTRIES) */
	uint32		nchunks;
	uint32		nentries;
	uint32		nhash_pages;
	uint32		nalloc_hash;
	uint32		nused;
	uint32		ntomb;
	uint32		ndir_pages;
	uint32		hash_full;
	uint32		_pad[5];
	dsa_pointer hash_pages[OVF_ROOT_HASH_PAGES];
	dsa_pointer chunks[OVF_ROOT_INLINE_CHUNKS];
	dsa_pointer chunk_dirs[OVF_ROOT_DIR_PAGES];
} OvfRoot;

StaticAssertDecl(sizeof(OvfHashPage) == sizeof(SiftRowLockChunk), "OvfHashPage must fit one spare chunk");
StaticAssertDecl(sizeof(OvfChunkDirPage) == sizeof(SiftRowLockChunk), "OvfChunkDirPage must fit one spare chunk");
StaticAssertDecl(sizeof(OvfRoot) == sizeof(SiftRowLockChunk), "OvfRoot must fit one spare chunk");
StaticAssertDecl(offsetof(OvfRoot, magic) == offsetof(SiftRowLockChunk, n), "OvfRoot.magic must overlay SiftRowLockChunk.n");

static inline SiftRowLockChunk *
chunk_at(dsa_area *a, dsa_pointer p)
{
	return dsa_get_address(a, p);
}

static inline bool
is_root(const void *p)
{
	return ((const OvfRoot *) p)->magic == OVF_ROOT_MAGIC;
}

static inline uint32
ovf_hash(const SiftRowLockKey *k)
{
	uint64		h = (k->tid ^ ((uint64) k->locator.relNumber << 32) ^ ((uint64) k->locator.dbOid << 16)) * UINT64CONST(0x9E3779B97F4A7C15);

	h ^= h >> 33;
	h *= UINT64CONST(0xFF51AFD7ED558CCD);
	h ^= h >> 33;
	return (uint32) h;
}

static inline uint32
root_dir_index(const OvfRoot *r, uint32 cid)
{
	uint32		idx = (cid - OVF_ROOT_INLINE_CHUNKS) / OVF_DIR_CAP;

	SIFT_INVARIANT(cid >= OVF_ROOT_INLINE_CHUNKS && idx < r->ndir_pages && r->ndir_pages <= OVF_CUR_DIR_PAGES,
				   "row lock chunk id %u out of directory bounds (ndir_pages=%u)", cid, r->ndir_pages);
	return idx;
}

static inline uint32
root_chunk_cap(const OvfRoot *r)
{
	return OVF_ROOT_INLINE_CHUNKS + r->ndir_pages * OVF_DIR_CAP;
}

static inline uint32
root_max_entries(void)
{
	return ((OVF_CUR_HASH_PAGES << OVF_HPAGE_SHIFT) * 3U) / 4U - 1U;
}

static inline dsa_pointer
root_chunk_dp(dsa_area *a, const OvfRoot *r, uint32 cid)
{
	if (cid < OVF_ROOT_INLINE_CHUNKS)
		return r->chunks[cid];
	return ((const OvfChunkDirPage *) dsa_get_address(a, r->chunk_dirs[root_dir_index(r, cid)]))->chunks[(cid - OVF_ROOT_INLINE_CHUNKS) % OVF_DIR_CAP];
}

static inline void
root_chunk_set(dsa_area *a, OvfRoot *r, uint32 cid, dsa_pointer dp)
{
	if (cid < OVF_ROOT_INLINE_CHUNKS)
		r->chunks[cid] = dp;
	else
		((OvfChunkDirPage *) dsa_get_address(a, r->chunk_dirs[root_dir_index(r, cid)]))->chunks[(cid - OVF_ROOT_INLINE_CHUNKS) % OVF_DIR_CAP] = dp;
}

static inline SiftRowLockChunk *
root_chunk(dsa_area *a, const OvfRoot *r, uint32 cid)
{
	return chunk_at(a, root_chunk_dp(a, r, cid));
}

static void
ovf_hash_insert(dsa_area *a, OvfRoot *r, const SiftRowLockKey *k, uint32 cid, uint32 idx, uint8 tg)
{
	uint32		cap = r->nhash_pages << OVF_HPAGE_SHIFT;
	uint32		mask = cap - 1;
	uint32		pos = ovf_hash(k) & mask;
	uint32		first_tomb = UINT32_MAX;
	uint32		cur_pg = UINT32_MAX;
	OvfHashPage *hp = NULL;

	if (r->nused >= cap - 1)
	{
		SIFT_INVARIANT(false, "row lock overflow hash table unexpectedly full (nused=%u, cap=%u)", r->nused, cap);
		return;
	}
	for (uint32 step = 0; step < cap; step++)
	{
		uint32		p = (pos + step) & mask;
		uint32		pg = p >> OVF_HPAGE_SHIFT;
		uint32		slot;

		if (pg != cur_pg)
		{
			cur_pg = pg;
			hp = dsa_get_address(a, r->hash_pages[pg]);
		}
		slot = hp->slots[p & OVF_HPAGE_MASK];
		if (slot == OVF_SLOT_EMPTY)
		{
			if (first_tomb != UINT32_MAX)
			{
				p = first_tomb;
				pg = p >> OVF_HPAGE_SHIFT;
				if (pg != cur_pg)
					hp = dsa_get_address(a, r->hash_pages[pg]);
				r->ntomb--;
			}
			hp->slots[p & OVF_HPAGE_MASK] = OVF_SLOT_PACK(cid, tg, idx);
			r->nused++;
			return;
		}
		if (slot == OVF_SLOT_TOMB && first_tomb == UINT32_MAX)
			first_tomb = p;
	}
	if (first_tomb != UINT32_MAX)
	{
		hp = dsa_get_address(a, r->hash_pages[first_tomb >> OVF_HPAGE_SHIFT]);
		hp->slots[first_tomb & OVF_HPAGE_MASK] = OVF_SLOT_PACK(cid, tg, idx);
		r->ntomb--;
		r->nused++;
	}
	else
		SIFT_INVARIANT(false, "row lock overflow hash table has no empty or tombstone slot");
}

static void
ovf_hash_rebuild(dsa_area *a, OvfRoot *r, uint32 new_pages)
{
	r->nhash_pages = new_pages;
	r->nused = 0;
	r->ntomb = 0;
	r->hash_full = 0;
	for (uint32 p = 0; p < new_pages; p++)
		memset(dsa_get_address(a, r->hash_pages[p]), 0, sizeof(OvfHashPage));
	for (uint32 cid = 0; cid < r->nchunks; cid++)
	{
		SiftRowLockChunk *c = root_chunk(a, r, cid);

		for (uint32 i = 0; i < c->n; i++)
			ovf_hash_insert(a, r, &c->entries[i].key, cid, i, c->tags[i]);
	}
}

static SiftRowLockEntry *
ovf_hash_find(dsa_area *a, const OvfRoot *r, const SiftRowLockKey *k, uint32 *out_pos, uint32 *out_cid, uint32 *out_idx, uint8 **tag)
{
	uint32		cap = r->nhash_pages << OVF_HPAGE_SHIFT;
	uint32		mask = cap - 1;
	uint32		pos = ovf_hash(k) & mask;
	uint8		tg = sift_rowlock_tag(k);
	uint32		cur_pg = UINT32_MAX;
	OvfHashPage *hp = NULL;

	for (uint32 step = 0; step < cap; step++)
	{
		uint32		p = (pos + step) & mask;
		uint32		pg = p >> OVF_HPAGE_SHIFT;
		uint32		slot;

		if (pg != cur_pg)
		{
			cur_pg = pg;
			hp = dsa_get_address(a, r->hash_pages[pg]);
		}
		slot = hp->slots[p & OVF_HPAGE_MASK];
		if (slot == OVF_SLOT_EMPTY)
			return NULL;
		if (slot == OVF_SLOT_TOMB || OVF_SLOT_TAG(slot) != tg)
			continue;
		{
			uint32		cid = OVF_SLOT_CID(slot);
			uint32		idx = OVF_SLOT_IDX(slot);
			SiftRowLockChunk *c = root_chunk(a, r, cid);

			if (memcmp(&c->entries[idx].key, k, sizeof(*k)) == 0)
			{
				if (out_pos != NULL)
					*out_pos = p;
				if (out_cid != NULL)
					*out_cid = cid;
				if (out_idx != NULL)
					*out_idx = idx;
				if (tag != NULL)
					*tag = &c->tags[idx];
				return &c->entries[idx];
			}
		}
	}
	return NULL;
}

static void
ovf_hash_delete_pos(dsa_area *a, OvfRoot *r, uint32 p)
{
	OvfHashPage *hp = dsa_get_address(a, r->hash_pages[p >> OVF_HPAGE_SHIFT]);

	hp->slots[p & OVF_HPAGE_MASK] = OVF_SLOT_TOMB;
	r->nused--;
	r->ntomb++;
}

static bool
ovf_hash_delete_key(dsa_area *a, OvfRoot *r, const SiftRowLockKey *k, uint32 *out_cid, uint32 *out_idx)
{
	uint32		pos;

	if (ovf_hash_find(a, r, k, &pos, out_cid, out_idx, NULL) == NULL)
		return false;
	ovf_hash_delete_pos(a, r, pos);
	return true;
}

#endif							/* SIFT_TBL_F2_LOCK_OVF_HASH_H */
