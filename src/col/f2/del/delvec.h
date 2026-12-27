/*
 * col/delvec.h - the deletion vector of a part of format major 2: immutable, copy on write.
 *
 * Deleting rows of a part writes a new vector that holds the rows of the old one and the new ones, and swaps it in with a commit of the manifest; the old one is queued for reuse.
 * Per granule the dead rows are kept as the container that is smallest for their count: a sorted array of 16-bit row numbers up to 512 rows, a bitmap of the 8192 rows beyond,
 * and nothing at all once every row of the granule is dead. A deleter that is not yet settled (not committed before the oldest snapshot) is kept beside its rows as (xmax, cmax),
 * and dropped by the first rewrite that finds the delete committed and old (kept as dead), or aborted (the row is alive again).
 */
#ifndef SIFT_DELVEC_H
#define SIFT_DELVEC_H

#include "core/host.h"

#include "utils/snapshot.h"

#include "col/granule/granule.h"
#include "core/extent.h"

#define SIFT_DV_ARRAY_MAX		512

#define SIFT_DV_FLAG_DELTA_TAIL	(UINT16_C(1) << 3)	/* the vector has chunks past its base: h->pad is the length of the base (col/f2/del/delvec_delta.h) */

typedef struct SiftDvHeaderData
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		crc32c;			/* over the stream from byte 12 */
	uint32		ngranules;
	uint64		part_gen;
	uint64		dv_gen;
	FullTransactionId xid_min;
	FullTransactionId xid_max;
	uint64		ndead_total;
	uint32		ndirty_granules;
	uint32		stream_len;		/* the bytes of the whole vector */
	uint32		nextents;		/* 1: the vector is one extent */
	uint32		pad;
} SiftDvHeaderData;

StaticAssertDecl(sizeof(SiftDvHeaderData) == 72, "SiftDvHeaderData must be 72 bytes");

typedef struct SiftDvCoverage
{
	uint32		nwords;
	uint32		bitmap_crc;
	uint32		entries_off;
	uint32		coverage_flags;
} SiftDvCoverage;

StaticAssertDecl(sizeof(SiftDvCoverage) == 16, "SiftDvCoverage must be 16 bytes");

typedef struct SiftDvGranuleEntry
{
	uint32		granule_id;
	uint16		kind;
	uint16		ndead;
	uint32		payload_off;
	uint32		xmax_off;		/* the (xmax, cmax) of each dead row in row order (of the granule once with SIFT_DVG_SINGLE_XMAX), or 0 */
	FullTransactionId xid_max;
} SiftDvGranuleEntry;

StaticAssertDecl(sizeof(SiftDvGranuleEntry) == 24, "SiftDvGranuleEntry must be 24 bytes");

typedef struct SiftDvXmaxEntry
{
	TransactionId xmax;
	CommandId	cmax;
} SiftDvXmaxEntry;

StaticAssertDecl(sizeof(SiftDvXmaxEntry) == 8, "SiftDvXmaxEntry must be 8 bytes");

/* The dead rows of one granule in memory, ascending */
typedef struct SiftDvGran
{
	uint32		granule_id;
	uint16		granule_rows;
	int			ndead;
	uint16	   *rows;
	SiftDvXmaxEntry *xmax;		/* parallel to rows */
	FullTransactionId xid_max;	/* the greatest deleter it keeps (invalid when it keeps none) */
} SiftDvGran;

typedef struct SiftDv
{
	uint64		part_gen;
	uint64		dv_gen;
	uint32		ngranules;
	int			ndirty;
	uint16		stream_flags;
	FullTransactionId stream_xid_max;
	SiftDvGran *gran;			/* ascending granule_id */
} SiftDv;

/* Whether the snapshot xc stands for sees a deletion of the row (xc NULL: any deletion it keeps) */

#define SIFT_DV_MASK_WORDS		(SIFT_GRANULE_ROWS / 64)

/*
 * Fills the 128 words (1024 bytes, 64-byte aligned) of a bitmap with the deletions of the granule that the snapshot sees (snap NULL: every one) and returns how many; 0 tells the
 * caller to pass no mask. A settled vector (no deleter kept) is a plain copy of its rows with no read of the clog.
 */
extern uint16 sift_dv_mask64(const SiftDvGran *g, Snapshot snap, uint64 *words128);

/* The rows of the granule whose deletion the snapshot sees, ascending, the first max of them in out; returns the number of all of them, which may be more than max */
extern uint16 sift_dv_visible_rows(const SiftDvGran *g, Snapshot snap, uint16 *out, uint16 max);

/* Reports to SERIALIZABLE the deleters of the granule the snapshot does not see: a reader that takes the rows of the vector as they are for it has read past their deletes */
extern void sift_dv_conflict_out(const SiftDvGran *g, Relation rel, Snapshot snap);

extern SiftDv *sift_dv_read(Relation rel, const SiftPartDesc *desc, uint32 part_id, const uint16 *granule_rows);

typedef struct SiftDvMask
{
	const uint64 *bits;
	int			ndead;
} SiftDvMask;

#endif							/* SIFT_DELVEC_H */
