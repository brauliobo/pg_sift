/*
 * core/reads.h - what the backends of a server paid to read what maintenance would spare them (core/reads.c): the rows decoded from a write buffer, the instructions a mark of the tombstone
 * log cost, the scans of an index. The sums are in the metapage (SiftMetaPageData.reads) and what a backend has not written yet.
 */
#ifndef SIFT_READS_H
#define SIFT_READS_H

#include "core/host.h"

typedef struct SiftMetaPageData SiftMetaPageData;
typedef struct SiftMetaReads SiftMetaReads;

/* The rows the backends of the server decoded from the buffer of generation gen to read it, since it was opened (core/reads.c): what its promotion is weighed against (maint_wbuf_read_due). The sum is in the metapage (SiftMetaPageData.reads) and what this backend has not written yet */
extern void sift_cwbuf_decoded_note(Relation index, uint64 gen, uint64 rows);
extern uint64 sift_cwbuf_decoded(Relation index, const SiftMetaPageData *meta, uint64 gen);
/*
 * The instructions the reads of the server paid for the marks of the tombstone log of generation loggen (a scan that read a unit page by page for a mark in its range of heap
 * blocks, or did without its pre-aggregate: col/f1/scan/unit.c), what the fold of the marks is weighed against (sift_col_fold_due); whether this backend paid some since the last call
 */
extern void sift_col_marks_note(Relation index, uint64 loggen, uint64 instr);
extern uint64 sift_col_marks_paid(Relation index, const SiftMetaPageData *meta, uint64 loggen);
/*
 * A scan of the index begins (the metapage as the scan read it): counted in the sum of the scans that the merge of the overlays is weighed against (core/reads.c says how a scan counts), and what the metapage has
 * for them plus what this backend has not written yet
 */
extern void sift_scans_note(Relation index, const SiftMetaPageData *meta);
extern uint64 sift_scans_paid(Relation index, const SiftMetaPageData *meta);
/* Does this backend hold sums not written to the metapage of the index; write them, except those whose rule is met already (the callers' due functions, NULL for a sum the index has none of): the end of a statement (core/reads.c) */
extern bool sift_reads_pending(Oid index);
extern void sift_reads_flush(Relation index, bool (*wbuf_met) (Relation), bool (*marks_met) (Relation), SiftMetaReads *scans);
extern bool sift_col_marks_take(void);
#ifdef SIFT_TESTING
extern void sift_uniq_persist_stats(uint64 *stores, uint64 *hits);

typedef struct SiftPreaggReadStats
{
	uint64		source_traversals;
	uint64		gran_reads;
	uint64		payload_cache_hits;
	uint64		cell_allocs;
	uint64		cell_borrows;
	uint64		fold_scratch_allocs;
	uint64		whole_part_folds;
	uint64		lookup_qual_parses;
	uint64		lookup_qual_hits;
	uint64		stored_opens;
	uint64		stored_reuses;
	uint64		shared_pass_hits;
	uint64		shared_dim_hits;
	uint64		shared_dist_hits;
	uint64		shared_comp_hits;
	uint64		cell_pass_evals;
	uint64		worker_reduced_cells;
	uint64		worker_reduced_groups;
	uint64		spine_probe_hits;
	uint64		spine_probe_misses;
	uint64		rank_sort_skips;
	uint64		soa_cells_decoded;
	uint64		rollup_priced;
	uint64		rollup_priced_pages;
} SiftPreaggReadStats;

extern SiftPreaggReadStats sift_preagg_read_stats;

#define SIFT_PREAGG_RSTAT(field) (sift_preagg_read_stats.field++)
#define SIFT_PREAGG_RSTAT_ADD(field, n) (sift_preagg_read_stats.field += (n))
#else
#define SIFT_PREAGG_RSTAT(field) ((void) 0)
#define SIFT_PREAGG_RSTAT_ADD(field, n) ((void) 0)
#endif

#endif							/* SIFT_READS_H */
