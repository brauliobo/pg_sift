/*
 * core/f1/dirchain/int.h - the per-backend memo of whole directory chains (core/f1/dirchain/memo.c) as core/f1/dirchain/dirchain.c uses it.
 */
#ifndef SIFT_CORE_DIRCHAIN_INT_H
#define SIFT_CORE_DIRCHAIN_INT_H

#include "core/host.h"

#include "lib/ilist.h"

#include "core/cache_lru.h"
#include "core/f1/dirchain/dirchain.h"

typedef struct DirMemo
{
	RelFileLocator rel;			/* hash key */
	SiftCacheLruNode node;
	BlockNumber root;
	uint64		version;
	Size		bytes;
	SiftDirChain chain;			/* leaf, inner and blocks point into data */
	int			nsegs;
	SiftSegEntry *segs;
	char	   *data;
} DirMemo;

extern DirMemo *sift_dirchain_memo_keep(Relation index, uint64 version, const SiftSegEntry *segs, int nsegs, const SiftDirChain *chain);
extern DirMemo *sift_dirchain_memo_find(Relation index, BlockNumber root, uint64 version);

#endif
