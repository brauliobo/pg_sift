/*
 * col/l0_slab.h - the OLTP micro-slab of a partition (format major 2): the rows of a transaction that are too few to be a part (fewer than SIFT_L0_MICRO_MIN in the partition)
 * are appended as one or more batches (each at most SIFT_L0_MICRO_MIN rows) to a chain of SIFT_PT_L0_SLAB pages that hangs from the partition's entry, under the partition's lock. A batch of SIFT_L0_COMPACT_ROWS rows or more is a 96-byte record
 * header and a granule record (col/granule.h) of its rows, so a reader decodes it with the kernels of a part. A smaller one is SIFT_L0_BATCH_ROW_COMPACT: a 16-byte header and its rows one
 * after the other (the address as the difference to the last, an integer as a varint, two bits for the state of each column), which a granule record's table of chunks would outweigh. A slab that reaches SIFT_L0_SLAB_MAX_PAGES pages or
 * SIFT_L0_SLAB_FLUSH_ROWS rows is sealed, and sift_l0_slab_flush turns it into a sorted part and drops the chain.
 */
#ifndef SIFT_L0_SLAB_H
#define SIFT_L0_SLAB_H

#include "core/host.h"

#include "utils/snapshot.h"

#include "col/f2/del/pend.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/xlog.h"

#define SIFT_L0_SLAB_ADAPT_MAX_PAGES 4096		/* 32 MB adaptive async headroom */
#define SIFT_L0_SLAB_FLUSH_ROWS	4096

typedef struct SiftL0SlabPageData
{
	uint32		magic;
	uint16		flags;
	uint16		nbatches;		/* inline batches of the page; 0 for a SIFT_L0_SLAB_HEAPREF or SIFT_L0_SLAB_SHARD_DIR page */
	uint32		crc32c;
	union
	{
		BlockNumber next_blk;	/* a forward chain: the newer page */
		BlockNumber prev_blk;	/* SIFT_L0_SLAB_REV: the older page */
	};
	uint16		page_rows;		/* the rows of this page */
	uint16		chain_pages;	/* the pages of the chain at the time the page was written (a reverse chain only) */
	uint32		chain_rows;		/* the rows of the chain at the time the page was written (a reverse chain only) */
	FullTransactionId min_xid;
	FullTransactionId max_xid;
} SiftL0SlabPageData;

StaticAssertDecl(sizeof(SiftL0SlabPageData) == 40, "SiftL0SlabPageData must be 40 bytes");

typedef struct SiftL0BatchHeader
{
	uint16		nrows;
	uint16		flags;
	uint32		bytes;			/* the record, header included, a multiple of 8 */
	uint32		xmin;
	uint32		cmin;
	uint8		key_lo[SIFT_BOUND_BYTES];	/* the least and the greatest key of its rows: a flushed part's range is the union */
	uint8		key_hi[SIFT_BOUND_BYTES];
} SiftL0BatchHeader;

StaticAssertDecl(sizeof(SiftL0BatchHeader) == 96, "SiftL0BatchHeader must be 96 bytes");

/* The rows of the chain at head, from the headers of its pages: one page read for each page of the chain, no batch decoded */
extern uint64 sift_l0_slab_rows(Relation rel, uint64 part_id, BlockNumber head);

/* The stamp of the chain at head: one page header read for each page, no batch decoded */
extern SiftChainStamp sift_l0_slab_stamp(Relation rel, uint64 part_id, BlockNumber head);

/* Reads the rows of the chain at head into rb (its kinds are those of the columns): a chain of batches as they are, a chain of heap references as the rows of the tuples snap sees; returns true when the chain holds heap references; the pages of the chain are returned when asked */
extern bool sift_l0_slab_read(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, BlockNumber **pages, int *npages);
extern bool sift_l0_slab_read_cols(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, const bool *want_cols);

/* Sorts the slab of the partition into an L0 part and commits it, the chain released; false when the partition has no slab (or, for _at, when its anchor is no longer expect_head) */
extern bool sift_l0_slab_flush(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec);

#endif							/* SIFT_L0_SLAB_H */
