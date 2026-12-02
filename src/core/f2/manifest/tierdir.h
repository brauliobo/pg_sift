/*
 * core/f2/manifest/tierdir.h - CoW B+tree interior page layout for the format major 2
 * tier directory (SIFT_PT_TIERDIR = 45).
 *
 * Leaf pages use SiftTierDirPageData (core/f2/tier.h, magic SIFT_TIERDIR_MAGIC,
 * next_blk = InvalidBlockNumber). Interior pages use SiftTierDirIntPageData
 * (magic SIFT_TIERDIR_INT_MAGIC) with the same 32-byte header and checksum offset.
 * Untouched subtrees are shared copy-on-write across commits so updating k refs
 * reads and writes O(k * log N) pages instead of rewriting the whole directory.
 */
#ifndef SIFT_MANIFEST_TIERDIR_H
#define SIFT_MANIFEST_TIERDIR_H

#include "core/host.h"
#include "core/f2/tier.h"

#define SIFT_TIERDIR_INT_MAGIC	0x54524449U	/* "TRDI" */
#define SIFT_TIERDIR_TREE_HEIGHT	4

typedef struct SiftTierDirKey
{
	uint64		min_gen;		/* lowest part_gen in child subtree */
	uint64		max_gen;		/* highest part_gen in child subtree */
	BlockNumber child_blk;		/* child SIFT_PT_TIERDIR block */
	uint32		nrefs;			/* total SiftTierPartRef count in child subtree (> 0) */
} SiftTierDirKey;

StaticAssertDecl(sizeof(SiftTierDirKey) == 24, "SiftTierDirKey must be 24 bytes");

typedef struct SiftTierDirIntPageData
{
	uint32		magic;			/* SIFT_TIERDIR_INT_MAGIC */
	uint16		nentries;		/* 1..SIFT_TIERDIR_INT_CAP */
	uint16		level;			/* 1..SIFT_TIERDIR_TREE_HEIGHT */
	uint32		crc32c;			/* SIFT_PAGE_CRC_OFF */
	uint32		nrefs;			/* sum of keys[i].nrefs */
	uint64		manifest_version;
	uint64		tier_dir_gen;
	SiftTierDirKey keys[FLEXIBLE_ARRAY_MEMBER];
} SiftTierDirIntPageData;

StaticAssertDecl(offsetof(SiftTierDirIntPageData, keys) == 32, "SiftTierDirIntPageData header is 32 bytes");
StaticAssertDecl(offsetof(SiftTierDirIntPageData, crc32c) == SIFT_PAGE_CRC_OFF,
				 "interior tierdir checksum sits at SIFT_PAGE_CRC_OFF");

#define SIFT_TIERDIR_INT_CAP	((SIFT_PAGE_PAYLOAD - offsetof(SiftTierDirIntPageData, keys)) / sizeof(SiftTierDirKey))

StaticAssertDecl(SIFT_TIERDIR_INT_CAP >= 336, "interior tierdir page holds at least 336 child keys");

static inline void
sift_tier_int_page_fill(Page page, uint64 gen, uint64 manifest_version, uint16 level,
						const SiftTierDirKey *keys, int n)
{
	SiftTierDirIntPageData *in;
	uint32		total = 0;

	Assert(level >= 1 && level <= SIFT_TIERDIR_TREE_HEIGHT);
	Assert(n >= 1 && n <= (int) SIFT_TIERDIR_INT_CAP);
	sift_page_init_part(page, SIFT_PT_TIERDIR, gen, 0);
	in = (SiftTierDirIntPageData *) SiftPageGetData(page);
	in->magic = SIFT_TIERDIR_INT_MAGIC;
	in->nentries = (uint16) n;
	in->level = level;
	for (int i = 0; i < n; i++)
		total += keys[i].nrefs;
	in->nrefs = total;
	in->manifest_version = manifest_version;
	in->tier_dir_gen = gen;
	memcpy(in->keys, keys, (Size) n * sizeof(SiftTierDirKey));
	SiftPageSetUsed(page, offsetof(SiftTierDirIntPageData, keys) + (Size) n * sizeof(SiftTierDirKey));
	sift_page_seal(page);
}

#endif							/* SIFT_MANIFEST_TIERDIR_H */
