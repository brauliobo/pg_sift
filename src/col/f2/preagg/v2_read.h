/*
 * col/f2/preagg/v2_read.h - PAG2 preaggregate part and granule reader types and API (included by v2.h).
 */
#ifndef SIFT_PREAGG_V2_READ_H
#define SIFT_PREAGG_V2_READ_H

/* ---- reading ---- */

typedef struct SiftPreaggSpan
{
	uint32		refs;
	uint64		cap;
	void	   *owned;
	char		data[FLEXIBLE_ARRAY_MEMBER];
} SiftPreaggSpan;

static inline void sift_preagg_span_ref(SiftPreaggSpan *span) { if (span != NULL) span->refs++; }

static inline void
sift_preagg_span_unref(SiftPreaggSpan *span)
{
	if (span != NULL && --span->refs == 0)
	{
		if (span->owned != NULL) pfree(span->owned);
		pfree(span);
	}
}

typedef struct SiftPreaggRead
{
	uint32	   *dir;
	uint64		from, to;
	SiftPreaggSpan *span;
	SiftPreaggSpan *cell_span;
	uint64		cell_used;
} SiftPreaggRead;

typedef struct SiftPreaggPart
{
	const struct SiftPart *part;
	SiftPreaggSecHdr hdr;
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
	SiftPreaggSketchSpec sketches[SIFT_PREAGG_MAX_CUBES][SIFT_PREAGG_MAX_SKETCHES];
	uint64		sec_len;
	uint64		sec_base;
	uint16		sec_tag;
	SiftPreaggWireLayout wire_layout;
	SiftPreaggRead *read;
} SiftPreaggPart;

/* The header and the cubes of the section of the part, validated against its size; NULL when the part has none */
typedef bool (*SiftPreaggCopyKey)(void *arg, int leaf, int64 *key);
extern bool sift_preagg_v2_copy_granule(SiftPreaggBuild *build, Relation rel, const SiftPreaggPart *src, const char *section,
										uint32 from, uint32 to, const SiftGranuleDesc *gd, SiftPreaggCopyKey map_key, void *arg);
extern bool sift_preagg_v2_put_granule_cells(SiftPreaggBuild *b, int cube, uint32 to,
											 const void *cells, uint32 ncells, uint8 extra_flags,
											 const SiftGranuleDesc *gd);

extern SiftPreaggPart *sift_preagg_part_open(Relation rel, const struct SiftPart *part);
extern SiftPreaggPart *sift_preagg_part_open_section(Relation rel, const struct SiftPart *part, uint16 tag);

extern SiftPreaggPart *sift_preagg_part_open_embedded(Relation rel, const struct SiftPart *part, uint16 tag, uint64 off, uint64 len, int nvirtual);
extern uint32 sift_preagg_cube_skipped_grans(Relation rel, const SiftPreaggPart *pp, int cube);

struct SiftPreaggReadSpec;
struct SiftPreaggSoaGran;
typedef struct SiftPreaggGran
{
	uint32		ncells;
	uint32		granule;
	void	   *cells;
	Relation	rel;
	const SiftPreaggPart *pp;
	MemoryContext cx;
	SiftPartBuf dist;
	SiftPreaggSpan *span;
	bool		borrowed;
	bool		pruned_all;
	uint64		read_key;		/* the bounds the cells were read under, 0 for every cell */
	struct SiftPreaggSoaGran *soa;
} SiftPreaggGran;
extern void sift_preagg_gran_read(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, SiftPreaggGran *out);
extern void sift_preagg_gran_read_view(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, SiftPreaggGran *out);
extern void sift_preagg_gran_read_projected(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g,
											const struct SiftPreaggReadSpec *spec, SiftPreaggGran *out);

#include "core/reads.h"

/* The bytes of the set of distinct values a reference names */
extern uint8 *sift_preagg_dist_span_read(Relation rel, const SiftPreaggPart *pp, uint64 off, uint64 len);
extern uint8 *sift_preagg_dist_read(Relation rel, const SiftPreaggPart *pp, const SiftPreaggDistRef *ref);
extern uint8 *sift_preagg_gran_dist_read(Relation rel, const SiftPreaggGran *gran, const SiftPreaggDistRef *ref);
extern void sift_preagg_gran_dist_batch_read(Relation rel, const SiftPreaggGran *gran,
											 const SiftPreaggDistRef *const *refs, int n, const uint8 **out);

/* The values of the set: the codes (U32_LIST, DICT_BM) or the integers (I64_LIST), ascending; at most cap of them, else cap + 1 */
/* The same decoder on a compute thread: UINT32_MAX for a malformed list. */
extern uint32 sift_preagg_dist_decode(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *out, uint32 cap);
extern uint32 sift_preagg_dist_values(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *out, uint32 cap);

#endif							/* SIFT_PREAGG_V2_READ_H */
