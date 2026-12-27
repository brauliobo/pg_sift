#ifndef SIFT_CORE_F2_FFI_H
#define SIFT_CORE_F2_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "core/format_ux.h"
#include "core/host.h"
#include "core/f2/meta.h"
#include "core/f2/manifest/manifest.h"
#include "col/f2/meta.h"
#include "core/f2/fsm/fsm.h"

/* The chunks of the granules read, by the way they are coded */
typedef struct SiftF2Codecs
{
	uint64_t	constant;
	uint64_t	delta;
	uint64_t	packed;
	uint64_t	inlined;
	uint64_t	coded;
} SiftF2Codecs;

/* What an index holds: its parts and granules, and the codecs of a sample of its granules */
typedef struct SiftF2Census
{
	uint64_t	parts;
	uint64_t	granules;
	SiftF2Codecs codecs;
} SiftF2Census;

/* What the build chose by itself */
typedef struct SiftF2Choices
{
	bool		key_order;
	bool		paths;
	bool		scope;
} SiftF2Choices;

/*
 * row_bits: ceil(nrows / 64) words, bits past nrows zero. dense_bits: one more word than the valid rows need (it is read a word past its end); valid_bits: ceil(nrows / 64) words, of which the
 * bits past nrows are ignored. PDEP on a CPU where it is fast (core/cpu.h SIFT_CPU_BMI2_FAST), else a loop that takes a word of valid rows whole and a sparser one by bit.
 */
extern void sift_bits_scatter_valid(uint64 *row_bits, const uint64 *dense_bits, const uint64 *valid_bits, uint32 nrows);

typedef struct SiftWalk
{
	Relation	rel;
	const char *what;			/* the chain, for the report: "the L0 slab chain", ... */
	uint64		steps;
	uint64		bound;
} SiftWalk;

/* Builds the page p of n into img; pages are built from the last to the first, so page p may name blks[p + 1] */
typedef void (*SiftPagesFill) (char *img, int p, const BlockNumber *blks, int n, void *arg);

/* Writes the n pages on blks[], each built by fill as one full image */
extern void sift_f2_pages_write(Relation rel, const BlockNumber *blks, int n, SiftPagesFill fill, void *arg);

/* One block for a new page */
typedef BlockNumber (*SiftBlkAlloc) (Relation rel, void *arg);

/* Builds into img the page of the entries [from, from + cnt) of a chain, whose next page is at next (InvalidBlockNumber for the last) */
typedef void (*SiftChainFill) (char *img, int from, int cnt, BlockNumber next, void *arg);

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

typedef struct SiftF2Counts
{
	int64		parts;
	int64		slabs;
	int			partitions;
} SiftF2Counts;

typedef bool (*SiftF2PartitionFn) (Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail, const SiftPartDesc *parts, int nparts, void *arg);

extern bool sift_f2_maintenance_busy(Relation rel);
extern bool sift_f2_l0_backlog_due(Relation rel);
extern bool sift_f2_quarantine_info(Relation index, int *sqlerrcode, char *reason, Size reason_len);

typedef enum SiftF2BlockKind
{
	SIFT_BLK_META,
	SIFT_BLK_DIR,
	SIFT_BLK_LIST,
	SIFT_BLK_PART_TAIL,
	SIFT_BLK_PART,
	SIFT_BLK_PACKED,
	SIFT_BLK_DV,
	SIFT_BLK_SLAB,
	SIFT_BLK_PEND,
	SIFT_BLK_DELTA,
	SIFT_BLK_SCOPE_DIR,
	SIFT_BLK_SCOPE,
	SIFT_BLK_PROJ_DIR,
	SIFT_BLK_PROJ,
	SIFT_BLK_JRNL,
	SIFT_BLK_WIDE,
	SIFT_BLK_TIER,
	SIFT_BLK_FSM_LIST,
	SIFT_BLK_SLAB_FREE,
	SIFT_BLK_FREE,
	SIFT_BLK_POOL,
	SIFT_BLK_STRUCT_PENDING,
	SIFT_NBLK_KINDS
} SiftF2BlockKind;

typedef void (*SiftF2BlockEmit) (void *ctx, SiftF2BlockKind kind, uint64 gen, BlockNumber start, uint32 nblocks);

#endif
