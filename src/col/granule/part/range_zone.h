#ifndef SIFT_COL_RANGE_ZONE_H
#define SIFT_COL_RANGE_ZONE_H

#include "postgres.h"

#include "col/granule/granule.h"
#include "utils/relcache.h"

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
extern void sift_range_zone_build(SiftPartBuf *out, uint32 g, int nrows, const struct SiftColIn *cols, int ncols, const Oid *types);
extern const SiftRangeZone *sift_range_zone_read(Relation rel, const struct SiftPart *part, int *n);
extern void sift_range_zone_join(SiftPartBuf *out, Relation rel, const struct SiftPart *part, uint32 goff);

#endif
