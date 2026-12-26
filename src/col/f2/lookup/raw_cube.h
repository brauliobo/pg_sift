/*
 * col/f2/lookup/raw_cube.h - Format 2.4 lookup-independent intermediate cubes
 * (SEC_LOOKUP_RAW_CUBE, 0x021C).
 *
 * Groups contribution states by (non-derived dims, fk, raw_k0 [, raw_k1] [, bypass])
 * so high-fanout lookup mapping changes remap existing states into new output
 * groups with 0 base granule decodes.
 */
#ifndef SIFT_LOOKUP_RAW_CUBE_H
#define SIFT_LOOKUP_RAW_CUBE_H

#include "col/f2/lookup/sec.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/rdep.h"
#include "host_pg/ffi_pg.h"

typedef struct SiftLookupDictKey
{
	const char *p;
	uint32		len;
	uint32		hash;
} SiftLookupDictKey;

typedef struct SiftLookupDictEntry
{
	SiftLookupDictKey key;
	uint32		code;
} SiftLookupDictEntry;

typedef struct SiftLookupRawHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		ngranules;
	uint16		ncubes;
	uint16		n_raw;
	uint32		dict_off[2];
	uint32		dict_len[2];
	uint32		preagg_off;
	uint32		preagg_len;
} SiftLookupRawHdr;

StaticAssertDecl(sizeof(SiftLookupRawHdr) == 40, "SiftLookupRawHdr must be 40 bytes");

typedef struct SiftLookupRawCubePart
{
	SiftLookupRawHdr hdr;
	SiftPartDict dict[2];
	SiftPreaggPart *preagg;
	const char *pa_sec;
	uint64		pa_len;
} SiftLookupRawCubePart;

typedef struct SiftLookupRawCubeBuild SiftLookupRawCubeBuild;
struct SiftDerivedListCache;

extern bool sift_lookup_raw_copy_granule(SiftLookupRawCubeBuild *rc, const SiftDerivedListPart *src,
										 uint32 g, uint32 slot, const SiftGranuleDesc *gd);

extern const char *sift_lookup_raw_decode(const void *sec, uint64 len, int ncols,
										  SiftLookupRawHdr *h, SiftPartDict *dict);

#endif							/* SIFT_LOOKUP_RAW_CUBE_H */
