#ifndef SIFT_DELVEC_DELTA_H
#define SIFT_DELVEC_DELTA_H
#include "core/host.h"
#include "utils/snapshot.h"
#include "col/granule/granule.h"
#include "core/sift.h"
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
#define SIFT_DV_MASK_WORDS		(SIFT_GRANULE_ROWS / 64)
extern uint16 sift_dv_mask64(const SiftDvGran *g, Snapshot snap, uint64 *words128);
extern uint16 sift_dv_visible_rows(const SiftDvGran *g, Snapshot snap, uint16 *out, uint16 max);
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
typedef struct SiftDvOps
{
	void	   *ctx;
	bool		(*committed) (void *ctx, TransactionId xmax);	/* committed, whatever the snapshot */
	FullTransactionId (*fxid) (void *ctx, TransactionId xmax);	/* the full id of a deleter */
} SiftDvOps;
extern char *sift_dvd_serialize(const SiftDv *dv, const SiftDvOps *ops, uint32 *len);
extern char *sift_dvd_serialize_packed(const SiftDv *dv, const SiftGranuleDesc *dir, const SiftDvOps *ops, uint64 *len);
extern SiftDv *sift_dvd_deserialize_packed(const char *bytes, uint64 len, uint64 nrows, uint32 grow,
										const SiftGranuleDesc *dir, const SiftDvOps *ops, const char **why);
typedef struct SiftDvBuilder SiftDvBuilder;
extern SiftDvBuilder *sift_dvb_new(const SiftDvOps *ops, uint32 ngranules, uint64 part_gen, uint64 dv_gen);
extern void sift_dvb_gran(SiftDvBuilder *b, const SiftDvGran *g);
extern char *sift_dvb_finish(SiftDvBuilder *b, uint32 *len);
extern SiftDv *sift_dvd_deserialize(const char *bytes, uint32 len, uint64 part_gen, uint64 dv_gen, const uint16 *granule_rows, const SiftDvOps *ops, const char **why);
extern uint32 sift_dvd_base_crc(const char *bytes, uint32 base_len);
#ifndef SIFT_HREF_STANDALONE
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
typedef struct SiftDvStream
{
	char	   *bytes;
	uint32		len;
	uint64		dv_gen;
} SiftDvStream;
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
extern int	sift_dv_extents(Relation rel, const SiftPartDesc *d, SiftExtent **out);
extern uint32 sift_dv_stream_len(Relation rel, BlockNumber dv_blk);
extern bool sift_dv_stream_untailed(Relation rel, BlockNumber dv_blk, uint32 *len);
extern uint64 sift_dv_part_ndead(Relation rel, const SiftPartDesc *d);
extern uint32 sift_dv_refresh_desc(Relation rel, SiftPartDesc *d);
extern uint32 sift_dv_dirty_granules(Relation rel, const SiftPartDesc *d, const uint16 *granule_rows, uint32 ngranules, uint64 *dirty_bits);
#endif							/* !SIFT_HREF_STANDALONE */
#endif	/* SIFT_DELVEC_DELTA_H */
