/*
 * col/f1/scan/gmem.h - the rows of the write buffers sorted for the global order of a leaf (col/f1/scan/gorder.c reads them like the entries of a segment,
 * col/f1/scan/gmem.c makes and keeps them)
 */
#ifndef SIFT_COL_SCAN_GMEM_H
#define SIFT_COL_SCAN_GMEM_H

#include "col/f1/scan/int.h"

typedef struct GOrdPair
{
	int64		key;
	uint64		tid;
} GOrdPair;

typedef struct GOrdText
{
	const char *s;
	uint32		len;
	uint64		tid;
} GOrdText;

#ifdef SIFT_TESTING
extern PGDLLIMPORT uint64 sift_col_gkept_stat[4];
#else
#endif

typedef struct ColGOrdMem
{
	int			leaf;
	int			gleaf;			/* the rows of the group gval of this leaf only (-1: all) */
	int64		gval;
	uint32		n;				/* entries: nvals with a value by (key, address), then those without by address */
	uint32		nvals;
	int64	   *key;
	uint64	   *tid;
	/* numeric key: key and tid of a range hold its entries once the range is sorted (gmem_sort); raw holds them by range, unsorted */
	GOrdPair   *raw;
	uint32	   *bstart;			/* the first entry of each of the nb ranges of the key (nb + 1 values) */
	bool	   *bdone;
	uint32		nb;
	int			shift;			/* the range of a key is (key - kmin) >> shift */
	int64		kmin;
	uint32		collid;
	/* a text key: the key of an entry is the position of the first entry of its string; str[pos] (len[pos] bytes, in the batches of the buffers) is the string of the entry at pos,
	 * all set once its range is sorted. ent holds the rows by their order in the buffers, which the pairs of raw name */
	const char **str;
	uint32	   *len;
	GOrdText   *ent;
	bool		bytes;			/* the range of a string is that of its 8 bytes after the first plen, which all the strings share: the collation orders by bytes */
	uint32		plen;
	const char *pre;			/* the first plen bytes of every string */
	MemoryContext own;			/* the context of an order made for one group of a scan that reads the groups one after the other, deleted when the next group replaces it (else NULL) */
} ColGOrdMem;

/* by key, then address */
/* The batches whose rows the memory source sorts: those of the write buffers, then those of the units of the segments without an order block (src->gb) */
static inline const SiftColBatch *
gord_mem_batch(const SiftColSource *src, int i)
{
	return i < src->nmem ? src->mem[i].b : src->gb[i - src->nmem];
}

/* The kept orders (gmem.c) and the order of a set of entries, for the segments without a block (gfree.c) */
struct GOrdKept;

/* The rows of those batches */
extern uint64 gord_mem_rows(const SiftColSource *src);

#endif
