/*
 * core/f2/chain_io.h - the writes of new pages as full images (core/f2/meta.h SiftNewPageLog): the blocks are taken before any page is locked, and an error drops the open record and
 * gives back the buffers it holds before it goes on, so the cleanup of a caller (which frees those blocks again) never waits on a lock of its own backend.
 */
#ifndef SIFT_F2_CHAIN_IO_H
#define SIFT_F2_CHAIN_IO_H

#include "core/host.h"

#include "core/f2/meta.h"

/* Writes the pages of log, which an error lets go */
typedef void (*SiftNewLogBody) (SiftNewPageLog *log, void *arg);

/* Runs body with log open and ends log; an error drops its record and releases its buffers first */
extern void sift_f2_newlog_run(Relation rel, SiftNewLogBody body, void *arg);

/* Builds the page p of n into img; pages are built from the last to the first, so page p may name blks[p + 1] */
typedef void (*SiftPagesFill) (char *img, int p, const BlockNumber *blks, int n, void *arg);

/* Writes the n pages on blks[], each built by fill as one full image */
extern void sift_f2_pages_write(Relation rel, const BlockNumber *blks, int n, SiftPagesFill fill, void *arg);

/* One block for a new page */
typedef BlockNumber (*SiftBlkAlloc) (Relation rel, void *arg);

/* Builds into img the page of the entries [from, from + cnt) of a chain, whose next page is at next (InvalidBlockNumber for the last) */
typedef void (*SiftChainFill) (char *img, int from, int cnt, BlockNumber next, void *arg);

typedef struct SiftChainSpec
{
	int			n;				/* entries */
	int			cap;			/* entries a page holds */
	SiftBlkAlloc alloc;
	void	   *alloc_arg;
	SiftChainFill fill;
	void	   *arg;
} SiftChainSpec;

/* The chain of the n entries on ceil(n / cap) blocks of alloc, taken before any page is locked: its head, InvalidBlockNumber when n <= 0 */
extern BlockNumber sift_f2_chain_write(Relation rel, const SiftChainSpec *s);

/* Handles one validated page of a chain and returns its next block (InvalidBlockNumber at the end) */
typedef BlockNumber (*SiftChainPageFn) (Relation rel, BlockNumber blk, Page page, void *arg);

typedef struct SiftChainReadSpec
{
	const char *what;
	SiftPageType type;
	uint32		magic;			/* expected uint32 at SiftPageGetData(page), or 0 */
	uint64		gen;
	uint32		part_id;
	int		   *pages;			/* incremented once per read page if non-NULL */
	SiftChainPageFn on_page;
	void	   *arg;
} SiftChainReadSpec;

/* Walks a page chain from head with cycle detection, reads/validates each page into a local copy before releasing its buffer, and calls on_page */
extern void sift_f2_chain_read(Relation rel, BlockNumber head, const SiftChainReadSpec *s);

#endif							/* SIFT_F2_CHAIN_IO_H */
