/*
 * col/granule/part/int.h - what the files that write and read a part of granules share (col/granule.h).
 */
#ifndef SIFT_GRANULE_PART_INT_H
#define SIFT_GRANULE_PART_INT_H

#include "core/host.h"

#include "col/granule/int.h"

#define SIFT_DICTS_CHUNK	16384

/* The kind of an entry (SiftDictKind) is in the top 4 bits of nchunks, the chunks of a STR dictionary in the low 12: a part written before the kinds has kind 0 */
#define SIFT_DICT_KIND_SHIFT		12
#define SIFT_DICT_NCHUNKS_MASK		0x0FFFu
#define SIFT_DICT_ENTRY_KIND(nc)	((SiftDictKind) ((nc) >> SIFT_DICT_KIND_SHIFT))
#define SIFT_DICT_ENTRY_NCHUNKS(nc)	((uint16) ((nc) & SIFT_DICT_NCHUNKS_MASK))
#define SIFT_DICT_PACK_NC(kind, nc)	((uint16) (((uint16) (kind) << SIFT_DICT_KIND_SHIFT) | ((nc) & SIFT_DICT_NCHUNKS_MASK)))

extern uint32 *sift_part_dict_strings(Relation rel, const SiftPart *part);

typedef struct SiftDictsEntry
{
	uint16		col;
	uint16		nchunks;			/* SIFT_DICT_PACK_NC */
	uint32		n;
	uint64		off;
	uint64		len;
} SiftDictsEntry;

StaticAssertDecl(sizeof(SiftDictsEntry) == 24, "SiftDictsEntry must be 24 bytes");

/* The strings of one dictionary of a part, SIFT_DICTS_CHUNK to a list of the codec, appended to sec (SEC_DICTS); the entry of it */
extern SiftDictsEntry sift_part_put_str_dict(SiftPartBuf *sec, int c, const SiftDictEnc *d, const SiftCcPolicy *pol);

struct SiftFsst;

/* What the columns of a part are coded by besides their own dictionaries (part_codecs.c): per column a table of symbols or a zstd dictionary, with the bytes SEC_DICTS keeps; its memory context frees the zstd handles */
typedef struct SiftPartCodecs
{
	MemoryContext cx;
	int			ncols;
	int			nentries;		/* the columns with raw bytes: the entries these add to SEC_DICTS */
	struct SiftFsst **fsst;
	void	  **cdict;
	uint8	  **raw;
	uint32	   *rawlen;
} SiftPartCodecs;

/* adopt: the dictionaries of a part the rows come mostly from, whose tables are kept for the columns where they still pay */
extern SiftPartCodecs *sift_part_codecs_train(const SiftRows *rows, SiftCompressTier tier, SiftDictEnc *const *dicts, const SiftColPromo *promos, const SiftPartDicts *adopt);
extern void sift_part_codecs_free(SiftPartCodecs *pc);

/* The bytes of the header of a granule of the part: its chunk table holds the _tid and every column */
static inline uint32
sift_part_granule_hdrlen(const SiftPart *part)
{
	return offsetof(SiftGranuleHeader, chunks) + (part->hdr.ncols + 1) * sizeof(SiftChunkRef);
}

/* The record of a granule lies inside SEC_GRANULES, holds the header and has the rows of a granule */
extern bool sift_part_granule_fits(const SiftPart *part, const SiftSecDirEntry *gs, const SiftGranuleDesc *gd);
/* The record of a granule starts with a header of the part and of the rows of its directory entry */
extern bool sift_part_granule_head_ok(const SiftPart *part, const char *rec, const SiftGranuleDesc *gd);

extern void sift_part_add_section(SiftSecInput *secs, int *n, uint16 tag, uint16 flags, const void *data, uint64 len, bool inl);

static inline Size
sift_part_zones_bytes(int nc, uint32 ng)
{
	return (Size) Max(nc, 1) * (Size) ng * sizeof(SiftZone);
}

static inline uint64
sift_part_inline_sec_bytes(const SiftSecInput *secs, int nsec)
{
	uint64		bytes = 0;

	for (int i = 0; i < nsec; i++)
		bytes += secs[i].tag == SEC_GRANULES || secs[i].tag == SEC_DICTS ? 0 : secs[i].len;
	return bytes;
}

extern void sift_part_add_tstride_section(SiftSecInput *secs, int *nsec, uint32 ng, uint32 *tstride_off,
										  const SiftPartBuf *tstride);
extern void sift_part_encode_schema(StringInfo out, int nc, const SiftColIn *cols, const SiftCellKind *kinds,
									const uint16 *sort_cols, const uint8 *sort_flags, int nsort,
									const SiftColPromo *promos, int npromo, const SiftPartColIdentity *col_ids,
									int ncol_ids, bool has_defaults, uint32 defaults_stamp);
extern void sift_granule_xid_bounds(const TransactionId *xmin, int cnt, SiftGranuleIn *gi);

struct SiftColStatsBuilder;
struct SiftMStatsBuilder;
struct SiftAggTotalsBuilder;

typedef struct SiftGranuleSummaryState
{
	FullTransactionId pmin;
	FullTransactionId pmax;
	bool		unfrozen;
	SiftPartBuf *range_zones;
	SiftPartBuf *tstride;
	SiftPartBuf *excs;
	SiftPartBuf *vers;
	struct SiftColStatsBuilder *col_stats;
	struct SiftMStatsBuilder *mstats;
	struct SiftAggTotalsBuilder *agg_totals;
	uint64		comp_bytes;
} SiftGranuleSummaryState;

extern void sift_granule_summarize(uint32 g, int cnt, int nc, const SiftGranuleIn *gi, const SiftColIn *gcols,
								   const char *rec, SiftGranuleDesc *gd, SiftTidIndexEntry *tix, uint32 *tid_end,
								   SiftZone *zones_out, Size zone_stride, const Oid *range_types, int time_col,
								   uint32 *tstride_off, const TransactionId *xmin, const CommandId *cmin,
								   const SiftDictEnc *const *dicts, SiftGranuleSummaryState *st);

#endif							/* SIFT_GRANULE_PART_INT_H */
