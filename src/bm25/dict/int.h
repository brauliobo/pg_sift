/*
 * dict_int.h - what dict.c (reader) and dict_write.c share: the dictionary structs, the block iterator and prefix8.
 */
#ifndef SIFT_BM25_DICT_INT_H
#define SIFT_BM25_DICT_INT_H


#include "core/cmp.h"
#include "bm25/dict/dict.h"
#include "core/varint.h"
#include "core/damage.h"


#define BLOCK_HDR_MAX	(2 + 1 + 10)

#define corrupt(...) SIFT_DAMAGE_INDEX(NULL, errmsg("sift dictionary is corrupted"), errdetail(__VA_ARGS__))

struct SiftDictWriter
{
	SiftStreamWriter *sw;
	bool		packed;			/* blocks of segment format 3 (bm25/dict/dict.h) */
	bool		pos2;			/* and of format 4 */
	bool		fmt64;			/* Format 2.1: 64-bit DICTIDX, BMW128, POS64, FST trailer */
	void	   *fst;			/* SiftFstBuilder * when fmt64 */
	SiftSpool  *fst_spool;
	uint64		fst_estimate;
	SiftSpoolPool *pool;		/* the segment writer's, which its other spools share */
	SiftSpool  *spool;			/* DICT bytes */
	uint64		dict_len;
	StringInfoData blk;			/* entries of the open block */
	int			nblk;
	uint64		blk_post;		/* post_base of the open block */
	uint64		post_end;		/* end of the last term blob */
	char		prev[SIFT_MAX_TERM_BYTES];
	int			prevlen;
	uint64		nterms;
	uint32		nslots;			/* terms that are not inline */
	SiftSpool  *idx;			/* DICTIDX bytes: one entry per block */
	uint64		nidx;
	uint64	   *root;			/* the first prefix of every SIFT_DICT_ROOT_FANOUT entries */
	uint64		maxroot;
};

typedef struct DictBlock
{
	uint8	   *data;
	uint32		cap;
} DictBlock;

struct SiftDict
{
	SiftStreamReader *sr;
	uint64		dict_off;
	uint64		dict_len;
	uint64		idx_off;
	uint64		nblocks;
	uint64		nterms;
	uint64	   *root;
	uint32		nroot;
	DictBlock	blk;
	bool		slots;			/* lookups count the terms without inline postings */
	bool		fmt64;			/* Format 2.1: 24-byte SiftDictIdx64, BMW128, POS64, FST */
	bool		fmt11;			/* Format 11: random-access sidecar metadata */
	uint64		fst_off;		/* stream offset of FST payload (0 = none) */
	uint64		fst_len;		/* bytes of FST payload */
	void	   *fst;			/* lazily loaded SiftFst * */
	MemoryContext mcxt;
};

/* Decoding position inside a copied block */
typedef struct BlockIter
{
	const uint8 *p;
	const uint8 *end;
	int			left;
	bool		packed;			/* the block is of segment format 3 */
	bool		pos2;			/* and of format 4 */
	bool		fmt64;			/* and of Format 2.1 */
	bool		fmt11;			/* and of Format 11 */
	uint64		post;
	uint32		slot;			/* of the next term without inline postings */
	char		term[SIFT_MAX_TERM_BYTES];
	int			len;
} BlockIter;

static inline uint64
prefix8(const char *s, int len)
{
	uint64		p = 0;

	for (int i = 0; i < 8; i++)
		p = p << 8 | (i < len ? (uint8) s[i] : 0);
	return p;
}



#endif
