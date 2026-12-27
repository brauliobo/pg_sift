#ifndef SIFT_GRANULE_PART_INT_H
#define SIFT_GRANULE_PART_INT_H

#include "core/host.h"
#include "col/granule/filter.h"
#include "col/granule/granule.h"
#include "postgres.h"
#include "utils/relcache.h"

/* The kind of an entry (SiftDictKind) is in the top 4 bits of nchunks, the chunks of a STR dictionary in the low 12: a part written before the kinds has kind 0 */
#define SIFT_DICT_KIND_SHIFT		12
#define SIFT_DICT_NCHUNKS_MASK		0x0FFFu
#define SIFT_DICT_PACK_NC(kind, nc)	((uint16) (((uint16) (kind) << SIFT_DICT_KIND_SHIFT) | ((nc) & SIFT_DICT_NCHUNKS_MASK)))

typedef struct SiftDictsEntry
{
	uint16		col;
	uint16		nchunks;			/* SIFT_DICT_PACK_NC */
	uint32		n;
	uint64		off;
	uint64		len;
} SiftDictsEntry;

StaticAssertDecl(sizeof(SiftDictsEntry) == 24, "SiftDictsEntry must be 24 bytes");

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

/* The bytes of the header of a granule of the part: its chunk table holds the _tid and every column */
static inline uint32
sift_part_granule_hdrlen(const SiftPart *part)
{
	return offsetof(SiftGranuleHeader, chunks) + (part->hdr.ncols + 1) * sizeof(SiftChunkRef);
}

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

typedef struct SiftVersV2Hdr
{
	uint32		magic;
	uint16		version;
	uint8		bit_width;		/* 0, 1, 2, 4, 8, or 16 */
	uint8		flags;			/* 0 */
	uint32		palette_n;		/* 1..SIFT_VERS_V2_PALETTE_MAX */
	uint32		total_rows;		/* sum of nrows of granules stored in SEC_VERS */
} SiftVersV2Hdr;

StaticAssertDecl(sizeof(SiftVersV2Hdr) == 16, "SiftVersV2Hdr must be 16 bytes");

static inline uint64
sift_vers_v2_indices_off(uint32 palette_n)
{
	return sizeof(SiftVersV2Hdr) + (uint64) palette_n * sizeof(SiftRowVer);
}

/* Encode raw SiftRowVer[nrows] into compact palette+bit-packed form if strictly smaller; returns true on encode. */
extern bool sift_vers_v2_encode(const SiftRowVer *rows, uint64 nrows, char **out_buf, uint64 *out_len);

/* Validate header against section length and expected row count; returns NULL when valid, else error message. */
extern const char *sift_vers_v2_validate_hdr(const void *hdr_bytes, uint64 sec_len, uint64 expect_rows, SiftVersV2Hdr *out_hdr);

/* Full section validation (header + every packed index < palette_n); returns NULL when valid. */
extern const char *sift_vers_v2_validate(const void *sec, uint64 len, uint64 expect_rows);

/* Decode a contiguous slice of nrows starting at bit_off (0..7) in packed_bytes into out[0..nrows-1]. Returns false if any index >= palette_n. */
extern bool sift_vers_v2_decode_slice(const SiftRowVer *palette, uint32 palette_n, uint8 bit_width,
									  const uint8 *packed_bytes, uint32 bit_off, uint32 nrows, SiftRowVer *out);

/* Replace vers with compact v2 encoding when allow_compact is true and it shrinks the section; sets SIFT_PART_F24_COMPACT_VERS in *fmt21_flags. */
extern bool sift_vers_v2_maybe_compact(bool allow_compact, SiftPartBuf *vers, uint32 *fmt21_flags);

struct SiftColIn;
struct SiftPart;
struct SiftRows;

typedef struct SiftRangeZone
{
	uint32		granule;
	uint16		col;
	uint16		pad;
	uint32		type;
	uint32		nvalues;
	int64		min[2];
	int64		max[2];
} SiftRangeZone;

StaticAssertDecl(sizeof(SiftRangeZone) == 48, "range zone must be 48 bytes");

extern Oid *sift_range_zone_types(Relation rel, const struct SiftRows *rows);
extern const SiftRangeZone *sift_range_zone_read(Relation rel, const struct SiftPart *part, int *n);

#endif	/* SIFT_GRANULE_PART_INT_H */
