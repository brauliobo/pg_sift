/*
 * col/f2/del/delvec_delta.h - the deletion vector with an in-place delta tail and a palette of deleters (spec 42 4), and the codec of the vector.
 *
 * SIFT_DV_FLAG_DELTA_TAIL: a one-page vector whose deleters are not settled takes the rows of a later DELETE where it ends, as SiftDvDeltaChunkHdr chunks past its base, in a
 * record of generic WAL that carries the chunks and a few header words: no new extent, no manifest commit. h->pad is the length of the base; the checksum covers the base only, with
 * the header words that appends change (xid_max, ndead_total, stream_len, pad) read as zero. The vector is rewritten whole (copy on write, one commit for all the parts of a
 * statement) when the page is full, when the deleters settle, and before a compaction counts its dead rows.
 *
 * SIFT_DVG_RLE_XMAX: a granule with 2 to 32 different deleters keeps them once, 8 bytes each, and a byte for each dead row that names its own, where it kept 8 bytes for each row.
 */
#ifndef SIFT_DELVEC_DELTA_H
#define SIFT_DELVEC_DELTA_H

#include "core/host.h"

#include "col/f2/del/delvec.h"
#include "col/f2/part/format.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/manifest/manifest.h"
#include "core/xid_cache.h"

#define SIFT_DV_DELTA_MAGIC			UINT16_C(0x4443)	/* "DC" */
#define SIFT_DV_DELTA_MAGIC32		UINT16_C(0x4434)	/* "D4": 32-bit granule_id for parts > 65,536 granules */
#define SIFT_DV_DELTA_MAX_MARKS		2048
#define SIFT_DV_DELTA_SETTLED		UINT16_C(1)			/* chunk_flags: the rows are plain dead rows (xmax and cmax are 0) */
#define SIFT_DVG_RLE_MAX_UNIQ		32
#define SIFT_DV_MAX_EXTENTS			((SIFT_PAGE_PAYLOAD - sizeof(SiftDvHeaderData)) / sizeof(SiftExtent))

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

#define SIFT_DV_CHUNK_BYTES(nmarks)	(sizeof(SiftDvDeltaChunkHdr) + (((nmarks) * sizeof(uint16) + 3) & ~(uint32) 3))
#define SIFT_DV_CHUNK32_BYTES(nmarks)	(sizeof(SiftDvDeltaChunkHdr32) + (((nmarks) * sizeof(uint16) + 3) & ~(uint32) 3))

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
static inline uint16
sift_dvd_span_rows(uint32 g, uint32 grow, uint64 nrows)
{
	uint64		at = (uint64) g * grow;

	return grow == 0 || grow > SIFT_GRANULE_ROWS || at >= nrows ? 0 : (uint16) Min((uint64) grow, nrows - at);
}

/* Least rows a dirty granule holds: a wholly dead granule has that many, and a listed row sits inside the granule. 0 when the entry is not one of those forms. */
static inline uint32
sift_dvd_bare_need(const char *bytes, uint32 len, const SiftDvGranuleEntry *e)
{
	uint16		kind = e->kind & SIFT_DVG_KIND_MASK;

	if (e->ndead == 0 || e->ndead > SIFT_GRANULE_ROWS)
		return 0;
	if (kind == SIFT_DV_ALL_DEAD)
		return e->ndead;
	if (kind == SIFT_DV_ARRAY16 && (uint64) e->payload_off + (uint64) e->ndead * sizeof(uint16) <= len)
	{
		uint16		row;

		memcpy(&row, bytes + e->payload_off + ((uint32) e->ndead - 1) * sizeof(uint16), sizeof(row));
		return (uint32) row + 1;
	}
	if (kind == SIFT_DV_BITMAP && (uint64) e->payload_off + SIFT_DV_BITMAP_BYTES <= len)
	{
		const uint8 *bm = (const uint8 *) (bytes + e->payload_off);
		uint32		need = 0;

		for (uint32 i = 0; i < SIFT_DV_BITMAP_BYTES; i++)
			for (uint32 bit = 0; bit < 8; bit++)
				if ((bm[i] & (1u << bit)) != 0)
					need = i * 8 + bit + 1;
		return need;
	}
	return 0;
}

/* True when every well-formed dead row sits in grows. A bad entry is left for the decoder. */
static inline bool
sift_dvd_bare_fit(const char *bytes, uint32 len, const uint16 *grows)
{
	const SiftDvHeaderData *h = (const SiftDvHeaderData *) bytes;
	const uint32 ent_off = sift_dv_entries_off(bytes);
	const SiftDvGranuleEntry *ent;

	if (h->ndirty_granules > h->ngranules || ent_off > len || (uint64) ent_off + (uint64) h->ndirty_granules * sizeof(*ent) > len)
		return false;
	ent = (const SiftDvGranuleEntry *) (bytes + ent_off);
	for (uint32 i = 0; i < h->ndirty_granules; i++)
	{
		uint32		id = ent[i].granule_id;
		uint16		kind = ent[i].kind & SIFT_DVG_KIND_MASK;
		uint32		need = id < h->ngranules && (i == 0 || id > ent[i - 1].granule_id) ? sift_dvd_bare_need(bytes, len, &ent[i]) : 0;

		if (need == 0)
			continue;
		if (need > grows[id] || (kind == SIFT_DV_ALL_DEAD && need != grows[id]))
			return false;
	}
	return true;
}

/*
 * Widths of a bare stream, written to grows[ngranules]. The stride is those widths when it accounts for every row, leaves no granule empty, and
 * holds every dead row. A byte cap can seal an earlier granule short of that stride, so the last granule is wider than the remainder and the stride
 * clips a dead row there. Each granule then has at least one row, a wholly dead granule has exactly its dead rows, every other dead row fits, and
 * the rows that remain fill those granules up to grow. The widths are one assignment: a row that fits only another does not.
 */
static inline bool
sift_dvd_bare_rows(const char *bytes, uint32 len, uint32 grow, uint64 nrows, uint16 *grows)
{
	const SiftDvHeaderData *h = (const SiftDvHeaderData *) bytes;
	const SiftDvGranuleEntry *ent;
	uint64		sum = 0;
	uint8	   *room;
	bool		ok;

	for (uint32 g = 0; g < h->ngranules; g++)
	{
		grows[g] = sift_dvd_span_rows(g, grow, nrows);
		if (grows[g] == 0)
			goto sealed_short;
		sum += grows[g];
	}
	if (sum == nrows && sift_dvd_bare_fit(bytes, len, grows))
		return true;

sealed_short:
	{
		const uint32 ent_off = sift_dv_entries_off(bytes);

		if (grow < 1 || grow > SIFT_GRANULE_ROWS || nrows < h->ngranules || nrows > (uint64) h->ngranules * grow ||
			h->ndirty_granules > h->ngranules || ent_off > len || (uint64) ent_off + (uint64) h->ndirty_granules * sizeof(*ent) > len)
			return false;
		ent = (const SiftDvGranuleEntry *) (bytes + ent_off);
	}
	room = palloc0(h->ngranules);
	sum = h->ngranules;
	for (uint32 g = 0; g < h->ngranules; g++)
	{
		grows[g] = 1;
		room[g] = 1;
	}
	for (uint32 i = 0; i < h->ndirty_granules; i++)
	{
		uint32		id = ent[i].granule_id;
		uint32		need = id < h->ngranules && (i == 0 || id > ent[i - 1].granule_id) ? sift_dvd_bare_need(bytes, len, &ent[i]) : 0;

		if (need == 0 || need > grow)
			goto done;
		if ((ent[i].kind & SIFT_DVG_KIND_MASK) == SIFT_DV_ALL_DEAD)
			room[id] = 0;
		if (need > grows[id])
		{
			sum += need - grows[id];
			grows[id] = (uint16) need;
		}
		if (sum > nrows)
			goto done;
	}
	for (uint32 g = 0; g < h->ngranules && sum < nrows; g++)
		if (room[g] != 0)
		{
			uint32		add = (uint32) Min(nrows - sum, (uint64) grow - grows[g]);

			grows[g] = (uint16) (grows[g] + add);
			sum += add;
		}
	ok = sum == nrows;
	pfree(room);
	return ok;
done:
	pfree(room);
	return false;
}
extern SiftDv *sift_dvd_deserialize_packed(const char *bytes, uint64 len, uint64 nrows, uint32 grow,
										const SiftGranuleDesc *dir, const SiftDvOps *ops, const char **why);

/* The serialized form made one granule at a time, in ascending granule order: a granule of rows, or one whose entry and bytes are another stream's and are copied as they are */
typedef struct SiftDvBuilder SiftDvBuilder;

extern SiftDvBuilder *sift_dvb_new(const SiftDvOps *ops, uint32 ngranules, uint64 part_gen, uint64 dv_gen);
extern void sift_dvb_gran(SiftDvBuilder *b, const SiftDvGran *g);
extern void sift_dvb_raw(SiftDvBuilder *b, const SiftDvGranuleEntry *src, const char *bytes);

/* The stream (palloc'd, *len its bytes); the builder is gone */
extern char *sift_dvb_finish(SiftDvBuilder *b, uint32 *len);

/* The vector of the stream, the delta tail merged; NULL with *why set when the stream is damaged (the checksum, a granule out of order or out of range, an index past the palette, a chunk with no magic) */
extern SiftDv *sift_dvd_deserialize(const char *bytes, uint32 len, uint64 part_gen, uint64 dv_gen, const uint16 *granule_rows, const SiftDvOps *ops, const char **why);

/* The parts of sift_dvd_deserialize that a reader of one granule at a time uses; each returns NULL, or what is wrong with the stream */

/* The header against the part and the generation, and the checksum; *base_len is the stream without its delta tail */
extern const char *sift_dvd_check_stream(const char *bytes, uint32 len, uint64 part_gen, uint64 dv_gen, uint32 *base_len);

/* The granule of entry e in g (its rows and deleters palloc'd, the caller's), prev the entry before it (NULL for the first) */
extern const char *sift_dvd_read_granule(SiftDvGran *g, const SiftDvGranuleEntry *e, const SiftDvGranuleEntry *prev, const SiftDvHeaderData *h, const char *bytes, uint32 end, const uint16 *granule_rows);

/* The granules the delta tail (bytes from..len) names, as the granules of dv alone (dv starts empty) */
extern const char *sift_dvd_read_tail(SiftDv *dv, const char *bytes, uint32 from, uint32 len, const uint16 *granule_rows, uint32 ngranules, const SiftDvOps *ops);

/* The rows of t added to g (both ascending); a row g has keeps its deleter */
extern void sift_dvd_gran_union(SiftDvGran *g, const SiftDvGran *t);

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

static inline bool
sift_dvd_part_takes(const SiftPartDesc *d)
{
	return d->dv_blk != InvalidBlockNumber && (d->flags & SIFT_PART_FLAG_DV_SETTLED) == 0 && d->ndead > 0;
}

typedef struct SiftDvAppend SiftDvAppend;
extern SiftDvAppend *sift_dv_prepare_delta(Relation rel, const SiftPartDesc *d, const SiftDvImage *img,
									  const SiftDvMark *marks, int n, MemoryContext cx);
extern void sift_dv_write_delta(Relation rel, const SiftPartDesc *d, const SiftDvAppend *append);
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
extern void sift_dv_release(Relation rel, const SiftPartDesc *d);
extern void sift_dv_extents_push(Relation rel, const SiftPartDesc *d, SiftExtent **v, int *n);

/* The vector of the part has a delete to settle before the horizon (an unknown greatest deleter is one) */
extern bool sift_dv_settle_due(const SiftPartDesc *d, FullTransactionId horizon);

/*
 * Settles the vector of the part into d for the commit of its partition: a new vector with a new dv_gen, or none where no dead row is left; every extent of the old one is pushed on
 * release (sift_dv_extents_push), for the commit to free with the descriptor that names them
 */
extern void sift_dv_settle_part(Relation rel, uint32 part_id, SiftPartDesc *d, FullTransactionId horizon, SiftExtent **release, int *nrelease);

/* The bytes of the vector at dv_blk, its delta tail included: what a cache of the decoded vector compares, as a delta changes them and not the generation */
extern uint32 sift_dv_stream_len(Relation rel, BlockNumber dv_blk);
/* *len: the bytes of the vector; false when a delta tail follows its base */
extern bool sift_dv_stream_untailed(Relation rel, BlockNumber dv_blk, uint32 *len);

/* The words of the page of the vector that a delta changes (its length, the dead rows, the greatest deleter, the LSN of the page): what a cache of what the vector means compares */
extern SiftChainStamp sift_dv_stamp(Relation rel, BlockNumber dv_blk);

/* The dead rows of a part: its vector's count, which the marks of a delta tail are in and the descriptor does not hold until the vector is rewritten */
extern uint64 sift_dv_part_ndead(Relation rel, const SiftPartDesc *d);
extern uint32 sift_dv_refresh_desc(Relation rel, SiftPartDesc *d);
/* Marks the granules with live entries in the part's deletion vector into dirty_bits (if non-NULL) and returns their count */
extern uint32 sift_dv_dirty_granules(Relation rel, const SiftPartDesc *d, const uint16 *granule_rows, uint32 ngranules, uint64 *dirty_bits);

/* Folds the delta tails of the parts of the partition into whole vectors (one manifest commit) before a compaction counts the dead rows: how many were folded */
extern int	sift_dv_consolidate(Relation rel, uint64 part_id, const uint8 *key_lo);

#endif							/* !SIFT_HREF_STANDALONE */

#endif							/* SIFT_DELVEC_DELTA_H */
