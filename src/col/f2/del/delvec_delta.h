#ifndef SIFT_DELVEC_DELTA_H
#define SIFT_DELVEC_DELTA_H

#include "core/host.h"
#include "utils/snapshot.h"
#include "col/granule/granule.h"
#include "core/extent.h"
#include "col/f2/l0/ffi.h"
#include "col/f2/del/pend.h"
#include "col/f2/part/format.h"
#include "core/f2/fsm/ffi.h"
#include "core/f2/manifest/manifest.h"
#include "core/runtime.h"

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

#ifndef SIFT_HREF_STANDALONE
struct SiftPartDesc;
#endif

#ifdef SIFT_TESTING
extern uint64 sift_test_dv_v2_neg_hits;
extern uint64 sift_test_dv_full_loads;
#endif

#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_col_del_fold_gate;	/* sift.test_col_del_fold_gate */
#define SIFT_DEL_FOLD_GATE() sift_test_hold(sift_test_col_del_fold_gate)
#else
#define SIFT_DEL_FOLD_GATE() ((void) 0)
#endif

typedef struct SiftDvDeltaChunkHdr
{
	uint16		magic;			/* SIFT_DV_DELTA_MAGIC */
	uint16		granule_id;
	uint16		nmarks;			/* 1..SIFT_DV_DELTA_MAX_MARKS, the row numbers that follow: uint16 row[nmarks], ascending, padded to 4 bytes */
	uint16		chunk_flags;
	TransactionId xmax;			/* the one deleter of every row of the chunk */
	CommandId	cmax;
} SiftDvDeltaChunkHdr;

StaticAssertDecl(sizeof(SiftDvDeltaChunkHdr) == 16, "SiftDvDeltaChunkHdr must be 16 bytes");

typedef struct SiftDvDeltaChunkHdr32
{
	uint16		magic;			/* SIFT_DV_DELTA_MAGIC32 */
	uint16		nmarks;			/* 1..SIFT_DV_DELTA_MAX_MARKS, the row numbers that follow: uint16 row[nmarks], ascending, padded to 4 bytes */
	uint32		granule_id;
	uint16		chunk_flags;
	uint16		pad;
	TransactionId xmax;			/* the one deleter of every row of the chunk */
	CommandId	cmax;
} SiftDvDeltaChunkHdr32;

StaticAssertDecl(sizeof(SiftDvDeltaChunkHdr32) == 20, "SiftDvDeltaChunkHdr32 must be 20 bytes");

/* What the codec asks of the transaction log and the epoch, so that it runs without a server */
typedef struct SiftDvOps
{
	void	   *ctx;
	bool		(*committed) (void *ctx, TransactionId xmax);	/* committed, whatever the snapshot */
	FullTransactionId (*fxid) (void *ctx, TransactionId xmax);	/* the full id of a deleter */
} SiftDvOps;

/* The serialized form of the vector, with the palette where it pays: palloc'd, *len its bytes */
extern char *sift_dvd_serialize(const SiftDv *dv, const SiftDvOps *ops, uint32 *len);
/* Packed granule preaggregates keep their source row counts after the settled vector. */
extern char *sift_dvd_serialize_packed(const SiftDv *dv, const SiftGranuleDesc *dir, const SiftDvOps *ops, uint64 *len);
/* Rows of granule g when a full granule holds grow rows and the part holds nrows. */

/* Least rows a dirty granule holds: a wholly dead granule has that many, and a listed row sits inside the granule. 0 when the entry is not one of those forms. */

/* True when every well-formed dead row sits in grows. A bad entry is left for the decoder. */

/*
 * Widths of a bare stream, written to grows[ngranules]. The stride is those widths when it accounts for every row, leaves no granule empty, and
 * holds every dead row. A byte cap can seal an earlier granule short of that stride, so the last granule is wider than the remainder and the stride
 * clips a dead row there. Each granule then has at least one row, a wholly dead granule has exactly its dead rows, every other dead row fits, and
 * the rows that remain fill those granules up to grow. The widths are one assignment: a row that fits only another does not.
 */
extern SiftDv *sift_dvd_deserialize_packed(const char *bytes, uint64 len, uint64 nrows, uint32 grow,
										const SiftGranuleDesc *dir, const SiftDvOps *ops, const char **why);

/* The serialized form made one granule at a time, in ascending granule order: a granule of rows, or one whose entry and bytes are another stream's and are copied as they are */
typedef struct SiftDvBuilder SiftDvBuilder;

extern SiftDvBuilder *sift_dvb_new(const SiftDvOps *ops, uint32 ngranules, uint64 part_gen, uint64 dv_gen);
extern void sift_dvb_gran(SiftDvBuilder *b, const SiftDvGran *g);

/* The stream (palloc'd, *len its bytes); the builder is gone */
extern char *sift_dvb_finish(SiftDvBuilder *b, uint32 *len);

/* The vector of the stream, the delta tail merged; NULL with *why set when the stream is damaged (the checksum, a granule out of order or out of range, an index past the palette, a chunk with no magic) */
extern SiftDv *sift_dvd_deserialize(const char *bytes, uint32 len, uint64 part_gen, uint64 dv_gen, const uint16 *granule_rows, const SiftDvOps *ops, const char **why);

/* The parts of sift_dvd_deserialize that a reader of one granule at a time uses; each returns NULL, or what is wrong with the stream */

/* The checksum a stream with a delta tail keeps: the base, the words that appends change read as zero */
extern uint32 sift_dvd_base_crc(const char *bytes, uint32 base_len);

#ifndef SIFT_HREF_STANDALONE

/* The ops over the transaction status of the backend: committed as the horizon cache tells (hc), the epoch of the cache for the full ids */
typedef struct SiftDvHorizon
{
	SiftXidHorizonCache hc;
	SiftDvOps	ops;
} SiftDvHorizon;

extern void sift_dvd_horizon_open(SiftDvHorizon *h);

typedef struct SiftDvAppend SiftDvAppend;
#ifdef SIFT_TESTING
extern uint64 sift_test_dv_appended;
#endif

/* A vector as its stream (sift_dvd_serialize, sift_dvb_finish) and the generation its pages carry */
typedef struct SiftDvStream
{
	char	   *bytes;
	uint32		len;
	uint64		dv_gen;
} SiftDvStream;

/* Writes the streams into extents of their own and fills in the dv fields of the descriptors: up to MAX_GENERIC_XLOG_PAGES one-page vectors to a record; the extents they replace are the caller's to release */
typedef struct SiftDvQPage
{
	BlockNumber blk;
	const char *bytes;
	uint32		n;
	uint64		gen;
	uint32		part_id;
} SiftDvQPage;

extern void sift_dv_write_streams_body(Relation rel, uint32 part_id, const SiftDvStream *streams, SiftPartDesc **descs, int n,
									   SiftUncommittedGuard *g, void (*write_fn) (Relation, const SiftDvQPage *, int));
extern void sift_dv_write_streams(Relation rel, uint32 part_id, const SiftDvStream *streams, SiftPartDesc **descs, int n, SiftUncommittedGuard *guard);

/* Extents occupied by a deletion vector (1 extent for single-extent vectors, 1 + nextents for multi-extent vectors); palloc'd in *out */
extern int	sift_dv_extents(Relation rel, const SiftPartDesc *d, SiftExtent **out);

/* The bytes of the vector at dv_blk, its delta tail included: what a cache of the decoded vector compares, as a delta changes them and not the generation */
extern uint32 sift_dv_stream_len(Relation rel, BlockNumber dv_blk);
/* *len: the bytes of the vector; false when a delta tail follows its base */
extern bool sift_dv_stream_untailed(Relation rel, BlockNumber dv_blk, uint32 *len);

/* The dead rows of a part: its vector's count, which the marks of a delta tail are in and the descriptor does not hold until the vector is rewritten */
extern uint64 sift_dv_part_ndead(Relation rel, const SiftPartDesc *d);
extern uint32 sift_dv_refresh_desc(Relation rel, SiftPartDesc *d);
/* Marks the granules with live entries in the part's deletion vector into dirty_bits (if non-NULL) and returns their count */
extern uint32 sift_dv_dirty_granules(Relation rel, const SiftPartDesc *d, const uint16 *granule_rows, uint32 ngranules, uint64 *dirty_bits);

#endif							/* !SIFT_HREF_STANDALONE */

#endif	/* SIFT_DELVEC_DELTA_H */
