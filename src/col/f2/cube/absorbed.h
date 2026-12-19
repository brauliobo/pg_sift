/*
 * col/f2/cube/absorbed.h - the deleted rows a summary no longer counts (SEC_SCOPE_ABSORBED, 0x0423).
 *
 * A summary counts every physical row of the granules it names except the rows of this section: settled deletes a refresh took out of its
 * cubes. A read subtracts only the deleted rows the section does not hold; an object without the section holds none.
 */
#ifndef SIFT_COL_CUBE_ABSORBED_H
#define SIFT_COL_CUBE_ABSORBED_H

#include "col/f2/cube/int.h"

#define SIFT_SCOPE_ABSORBED_MAGIC	0x53414253U	/* "SABS" */

typedef struct SiftScopeAbsorbedHdr
{
	uint32		magic;
	uint32		nentries;
	uint64		nrows;
} SiftScopeAbsorbedHdr;

/* The rows of one granule of a part, ascending, at rows[off .. off + n) */
typedef struct SiftScopeAbsorbedEnt
{
	uint64		part_gen;
	uint32		granule;
	uint32		n;
	uint64		off;
} SiftScopeAbsorbedEnt;

typedef struct SiftScopeAbsorbed
{
	uint32		nentries;
	uint64		nrows;
	SiftScopeAbsorbedEnt *ent;	/* by (part_gen, granule) */
	uint16	   *rows;
} SiftScopeAbsorbed;

extern void sift_scope_absorbed_read(const SiftScopeSection *sec, SiftScopeAbsorbed *out);
extern void sift_scope_absorbed_write(SiftScopeWrite *out, const SiftScopeAbsorbed *a);
extern const uint16 *sift_scope_absorbed_rows(const SiftScopeAbsorbed *a, uint64 part_gen, uint32 granule, uint32 *n);
extern uint64 sift_scope_absorbed_span_rows(const SiftScopeAbsorbed *a, uint64 part_gen, uint32 first, uint32 count);
extern void sift_scope_absorbed_add(SiftScopeAbsorbed *a, uint64 part_gen, uint32 granule, const uint16 *rows, uint32 n);
extern void sift_scope_absorbed_keep(SiftScopeAbsorbed *a, bool (*keep) (void *arg, uint64 part_gen), void *arg);

#endif
