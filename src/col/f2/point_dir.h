/*
 * col/f2/point_dir.h - SEC_POINT (0x0209), an optional section of a part of level 1 and up of an index (keyed or not): for each of at most SIFT_POINT_MAX_COLS keys whose values are nearly
 * all distinct, a hash table from a value to the rows that hold it (granule << 13 | row in it), so that a scan for one value or a few reads three pages of the section and the granules
 * of the rows it names, and not every granule of the part. A key is one column (an integer, a uuid, a text) or two to four columns whose values together are nearly all distinct. The lead
 * column of a keyed part has its marks (SEC_KEY_MARKS) and no directory. A reader that does not know the section, or its version, ignores it, and a part that holds it is joined with others
 * only by a rewrite; a part that moves alone carries it as it is (col/granule/part/join.c).
 *
 *   SiftPointHdr, then one SiftPointCol for each key, then for each key the bucket table (nbuckets + 1 entry numbers) and its entries (the rows, ascending in a bucket)
 *
 * The hashes are those of the format and never change (they are not the hashes of the aggregates, which may): the value of an integer is sift_fmix64 of it, of a string the words of its bytes
 * folded by sift_fmix64 (the length first, the last word padded with zeros), of a key of several columns the hashes of its columns folded in the order of SiftPointCol.leaves.
 */
#ifndef SIFT_F2_POINT_DIR_H
#define SIFT_F2_POINT_DIR_H

#include "postgres.h"

#include "lib/stringinfo.h"
#include "utils/rel.h"

#include "col/am.h"
#include "col/f2/part/format.h"
#include "col/granule/granule.h"
#include "core/hash.h"

#define SIFT_POINT_MAGIC		0x44544E50	/* "PNTD" */
#define SIFT_POINT_VERSION		2
#define SIFT_POINT_MAX_COLS		8
#define SIFT_POINT_MAX_COMP		4		/* columns of one key */
#define SIFT_POINT_MAX_VALUES	4096
#define SIFT_POINT_ROW_BITS		13

StaticAssertDecl(SIFT_GRANULE_ROWS <= (1 << SIFT_POINT_ROW_BITS), "a row of a granule is 13 bits");

typedef struct SiftPointHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncols;			/* keys */
} SiftPointHdr;

typedef struct SiftPointCol
{
	uint16		leaves[SIFT_POINT_MAX_COMP];	/* the columns of the key (the others SIFT_POINT_NO_LEAF) */
	uint8		key_kind;		/* SiftPointKeyKind */
	uint8		nleaves;		/* 1..SIFT_POINT_MAX_COMP */
	uint16		flags;			/* SIFT_PCOL_* */
	uint32		log2_buckets;
	uint32		nentries;
	uint32		off_buckets;	/* in the section: nbuckets + 1 uint32 */
	uint32		off_entries;	/* in the section: nentries uint32 */
	uint32		pad;
} SiftPointCol;

StaticAssertDecl(sizeof(SiftPointHdr) == 8, "the point directory header is 8 bytes");
StaticAssertDecl(sizeof(SiftPointCol) == 32, "a key of the point directory is 32 bytes");
StaticAssertDecl(offsetof(SiftPointCol, key_kind) == 8 && offsetof(SiftPointCol, log2_buckets) == 12 && offsetof(SiftPointCol, off_entries) == 24, "the layout of a key of the point directory");

/* The header of the section of an opened part (copied into cx), or NULL when it has none, or one of another version */
typedef struct SiftPointDir
{
	SiftSecDirEntry sec;
	SiftPointHdr hdr;
	SiftPointCol cols[SIFT_POINT_MAX_COLS];
} SiftPointDir;

/* The rows a scan for the values of one predicate has to look at: refs ascending and unique, empty when no row can hold a value */
typedef struct SiftPointCands
{
	uint32		n;
	uint32	   *ref;
	const SiftColPred *pred;	/* the predicate they are for: of a key of several columns, that of the first, and the others are tested on the rows it leaves */
	SiftColValue *vals;
	int			nvals;
	int			pred_idx;		/* and its place among the predicates of the scan */
	bool		str;			/* its column holds strings, not integers */
} SiftPointCands;

/* False when no key of the directory is one the predicates of the scan name by an equality or a short list of values on each of its columns; else the rows of the part that may satisfy it, from the pages of the section it needs */
extern bool sift_point_dir_cands(Relation rel, const SiftPart *part, const SiftPointDir *pd, const SiftColSchema *schema, const SiftColPred *preds, int npreds, MemoryContext cx, SiftPointCands *pc);

#endif							/* SIFT_F2_POINT_DIR_H */
