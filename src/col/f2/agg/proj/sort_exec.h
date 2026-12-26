/*
 * col/f2/agg/proj/sort_exec.h - the rows of a statement from an ordered projection: ORDER BY ... LIMIT k and key-range scans answered in the order of the projection, for a sift_col index and
 * a sift_table alike. The rows of every projection part the projection stands for (a sealed part with the deletion vector it was written from, every address visible to every snapshot) are
 * read lazily in the part's own order and merged with the rows of everything it does not stand for (the parts written since, the parts with a deletion vector, the partitions with deletes
 * pending, the slabs), which the host's scan hands out under the snapshot's visibility and which are kept in a bounded heap. The rows come out in the order of the projection's sort columns:
 * ascending or descending, NULLS FIRST or LAST, as its spec says. The caller asks for an order the projection has (col/f2/agg/proj/proj.h: sift_agg_sort_use), and for a text column only when the collation
 * of the statement compares bytes (col/f2/agg/proj/key.h: sift_agg_proj_collation_bytewise), since the projection keeps its strings in the order of their bytes.
 *
 * A part with key marks is sought: the predicates on its sort columns become ranges of the key space and only the granules the marks say can hold them are read, found by binary search over the
 * marks (col/f2/agg/proj/seek.h), then the part is read no further than the row past the last its first sort column can accept (an ascending column) or the rows the limit needs. A row that
 * holds an exception tag (a value its column could not keep) in a column a predicate tests is decided by the caller's vet function on the relation's own row before it counts toward the limit,
 * so every row handed out satisfies the statement's predicates; with vet_all the statement has quals no cell can judge and every row is vetted.
 *
 * A part the projection stands for through an overlay (SPS_OVERLAY) is read with the addresses its deletion vector has dead for the snapshot and its partition's pending deletes left out.
 * A statement that holds the leading sort column to a list (k0 = ANY (..)) reads one sought stream of every part for each value and merges the streams in the order of the statement.
 */
#ifndef SIFT_COL_F2_AGG_PROJ_SORT_EXEC_H
#define SIFT_COL_F2_AGG_PROJ_SORT_EXEC_H

#include "col/f2/agg/proj/host.h"
#include "col/f2/agg/proj/proj.h"
#include "core/f2/vis.h"

typedef struct SiftAggSortScan SiftAggSortScan;

/*
 * Whether the row at tid is visible in the relation (a HOT chain followed from its root) and, when quals, satisfies the statement's quals: for a row whose cells cannot judge them. guard: the
 * base part of the row, whose visibility map is trusted while the part is current (core/f2/vis.h); NULL for a row of no base part, which the heap decides
 */
typedef bool (*SiftAggSortVetFn) (void *arg, SiftVisF2Guard *guard, uint64 tid, bool quals);

/* For EXPLAIN: projection parts read and how many of them were sought by their marks, base parts read from the relation, rows the relation's scan found, granules left out and read so far */
typedef struct SiftAggSortStats
{
	int			nparts;
	int			nseeked;
	int			nbase;
	int64		nrest_rows;
	uint32		granules_skipped;
	uint32		granules_read;
} SiftAggSortStats;

#endif							/* SIFT_COL_F2_AGG_PROJ_SORT_EXEC_H */
