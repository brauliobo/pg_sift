#ifndef SIFT_DIR_MAINT_H
#define SIFT_DIR_MAINT_H

#include "postgres.h"

#include "datatype/timestamp.h"

#include "core/range.h"
#include "core/store/relocate.h"

typedef struct SiftDirectoryData SiftDirectoryData;
typedef struct SiftExtent SiftExtent;
typedef struct SiftMetaPageData SiftMetaPageData;
typedef struct SiftSegEntry SiftSegEntry;
typedef struct SiftWriteTarget SiftWriteTarget;

/*
 * SiftDirMutator that replaces segments in the directory: the generations old[0..nold) are dropped (their totals leave the metapage) and neu, if any,
 * takes the place of the first of them (its totals enter it), followed by more[0..nmore) (a merge that cut its output into partitions)
 */
typedef struct SiftMaintSwitch
{
	int			part_first;		/* the replacements neu[part_first, part_first + part_n) are partitions of the key (sift_dir_part_replace) */
	int			part_n;
	const uint8 (*part_lo)[SIFT_BOUND_BYTES];	/* the lower bound of each of them (NULL: unknown) */
	const uint64 *old;			/* generations replaced */
	int			nold;
	const SiftSegEntry *neu;	/* the replacement or NULL */
	const SiftSegEntry *more;	/* the replacements after neu */
	int			nmore;
	uint32		inserted;		/* the records of the write buffer the switch promotes (sift_col): added to the metapage's count of the rows that came in */
} SiftMaintSwitch;

extern void sift_maint_switch_segments(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg);

/* What a merge of in[0..n) replaces: their generations, their extents (to release) and their bytes */
typedef struct SiftMaintInputs
{
	uint64	   *gens;
	SiftExtent *release;
	int			nrelease;
	uint64		bytes;
} SiftMaintInputs;

extern SiftMaintInputs sift_maint_inputs(Relation index, const SiftSegEntry *in, int n);

/*
 * The directory switch that ends a promotion or a merge, in one place: old[0..nold) is replaced by neu (NULL: by nothing),
 * release[0..nrelease) is released, and the step is logged (what, docs; the bytes are those of neu); the blocks the step took through wt (NULL: none) pass to the directory in that switch
 */
extern void sift_maint_replace(Relation index, SiftWriteTarget *wt, const uint64 *old, int nold, const SiftSegEntry *neu, SiftExtent *release,
							   int nrelease, const char *what, TimestampTz start, int64 docs);

/* The same with nneu replacements (neu[0..nneu)), side by side where the first replaced segment was, in one switch */
extern void sift_maint_replace_n(Relation index, SiftWriteTarget *wt, const uint64 *old, int nold, const SiftSegEntry *neu, int nneu, SiftExtent *release,
								 int nrelease, const char *what, TimestampTz start, int64 docs);

extern void sift_maint_replace_partitions(Relation index, const uint64 *old, int nold, const SiftSegEntry *neu, int nneu, SiftExtent *release, int nrelease,
										 const char *what, TimestampTz start, int64 docs, int part_first, int part_n,
										 const uint8 (*part_lo)[SIFT_BOUND_BYTES]);

/* The promotion of a sealed write buffer of a sift_col index, which held `records` records (sift_cwbuf_summary): the one switch that replaces it also counts them as rows that came in */
extern void sift_maint_promote_n(Relation index, uint64 sealed, uint32 records, const SiftSegEntry *neu, int nneu, SiftExtent *release, int nrelease,
								 const char *what, TimestampTz start, int64 docs);

/*
 * VACUUM's space step (core/f1/store/store.h P7): the free blocks of the relation are worth giving back (a heap's thresholds), AccessExclusiveLock is
 * free right now, and then, with that lock keeping every reader and writer out and every released extent reusable at once
 * (sift_store_space_exclusive), the segments that end the file are written again into the free blocks below them (at most sift.vacuum_rewrite_limit megabytes in all, so the writes under the lock are bounded) and the free end of the file is cut.
 * The caller holds the maintenance lock exclusively. Reports at elevel what it did.
 */
extern void sift_maint_space(Relation rel, SiftRelocatePage relocate_page, int elevel);
extern BlockNumber sift_maint_space_budget(Relation rel, SiftRelocatePage relocate_page, int elevel, uint64 budget);
extern void sift_maint_space_rounds(Relation rel, SiftRelocatePage relocate_page, int elevel, uint64 budget);

#endif
