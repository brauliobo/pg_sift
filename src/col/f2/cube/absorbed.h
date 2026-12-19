/*
 * col/f2/cube/absorbed.h - the deleted rows and column deltas a summary already counts (SEC_SCOPE_ABSORBED, 0x0423).
 *
 * A summary counts every physical row of the granules it names except the rows of this section: settled deletes a refresh took out of its
 * cubes. A read subtracts only the deleted rows the section does not hold; an object without the section holds none.
 *
 * The cubes hold the rows of a part with the measure cells of the section patched in: the values its settled column deltas gave them when a
 * refresh last read them. A read patches in only the cells that differ; a part with no cells has none patched in. The digest of a part sums
 * sift_col_delta_cell_digest over its cells, so that a compaction that folds cells of the same values hands the summary its new granules.
 */
#ifndef SIFT_COL_CUBE_ABSORBED_H
#define SIFT_COL_CUBE_ABSORBED_H

#include "col/f2/cube/int.h"

#define SIFT_SCOPE_ABSORBED_MAGIC	0x53414253U	/* "SABS" */
#define SIFT_SCOPE_ABSORBED_DELTAS_MAGIC	0x53414244U	/* "SABD" */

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

/* After the rows, padded: the parts whose measure cells the cubes count, then their cells; seen is the horizon the refresh that last read the chains had */
typedef struct SiftScopeAbsorbedDeltasHdr
{
	uint32		magic;
	uint32		nparts;
	FullTransactionId seen;
	uint64		ncells;
} SiftScopeAbsorbedDeltasHdr;

/* The cells [off, off + n) of a part, by (granule, attnum, row) */
typedef struct SiftScopeAbsorbedDelta
{
	uint64		part_gen;
	uint64		digest;
	uint64		off;
	uint64		n;
} SiftScopeAbsorbedDelta;

/* A measure cell as a column delta patched it: val holds the bits of an int64 or a float8 */
typedef struct SiftScopeAbsorbedCell
{
	uint32		granule;
	uint16		row;
	int16		attnum;
	uint8		flags;
	uint8		pad[7];
	int64		val;
} SiftScopeAbsorbedCell;

typedef struct SiftScopeAbsorbed
{
	uint32		nentries;
	uint32		ndeltas;
	uint64		nrows;
	SiftScopeAbsorbedEnt *ent;	/* by (part_gen, granule) */
	uint16	   *rows;
	SiftScopeAbsorbedDelta *deltas;	/* by part_gen */
	uint64		ncells;
	SiftScopeAbsorbedCell *cells;
	FullTransactionId seen;		/* invalid: no refresh read the chains */
} SiftScopeAbsorbed;

extern void sift_scope_absorbed_read(const SiftScopeSection *sec, SiftScopeAbsorbed *out);
extern void sift_scope_absorbed_write(SiftScopeWrite *out, const SiftScopeAbsorbed *a);
extern const uint16 *sift_scope_absorbed_rows(const SiftScopeAbsorbed *a, uint64 part_gen, uint32 granule, uint32 *n);
extern uint64 sift_scope_absorbed_span_rows(const SiftScopeAbsorbed *a, uint64 part_gen, uint32 first, uint32 count);
extern void sift_scope_absorbed_add(SiftScopeAbsorbed *a, uint64 part_gen, uint32 granule, const uint16 *rows, uint32 n);
extern void sift_scope_absorbed_keep(SiftScopeAbsorbed *a, bool (*keep) (void *arg, uint64 part_gen), void *arg);
extern const SiftScopeAbsorbedDelta *sift_scope_absorbed_delta(const SiftScopeAbsorbed *a, uint64 part_gen);
extern void sift_scope_absorbed_set_cells(SiftScopeAbsorbed *a, uint64 part_gen, const SiftScopeAbsorbedCell *cells, uint64 n);
extern const SiftScopeAbsorbedCell *sift_scope_absorbed_cells(const SiftScopeAbsorbed *a, uint64 part_gen, uint32 granule, uint32 *n);
extern uint64 sift_scope_absorbed_cell_digest(const SiftScopeAbsorbedCell *c);

static inline uint64
sift_scope_absorbed_digest_of(const SiftScopeAbsorbed *a, uint64 part_gen)
{
	const SiftScopeAbsorbedDelta *d = sift_scope_absorbed_delta(a, part_gen);

	return d != NULL ? d->digest : 0;
}

#endif
