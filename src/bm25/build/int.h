/*
 * build_int.h - what build.c and build_runs.c share: the build state, the phases, the test hooks' macros and the functions that cross.
 */
#ifndef SIFT_BM25_BUILD_INT_H
#define SIFT_BM25_BUILD_INT_H

#include "postgres.h"

#include "access/heapam.h"
#include "access/parallel.h"
#include "access/tableam.h"
#include "catalog/index.h"
#include "commands/progress.h"
#include "common/int.h"
#include "executor/instrument.h"
#include "miscadmin.h"
#include "storage/buffile.h"
#include "storage/sharedfileset.h"
#include "tcop/tcopprot.h"
#include "utils/backend_progress.h"
#include "utils/backend_status.h"
#include "utils/fmgrprotos.h"
#include "utils/guc.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"

#include "bm25/am.h"
#include "bm25/doc.h"
#include "bm25/build/build.h"
#include "core/parbuild.h"
#include "core/spool.h"
#include "storage/condition_variable.h"
#include "table/dispatch.h"
#include "core/visibility/visibility.h"

#define UNIQUE_PARTITIONS 8

#define BATCH			1024
#define ULL(x)			((unsigned long long) (x))

typedef struct PageDoc
{
	ItemPointerData tid;
	uint32		off;			/* into the page's text arena */
	uint32		len;
	bool		keyed;			/* the doc has the unique key below */
	uint64		key;
	int64		attrs[SIFT_ATTR_MAXCOLS];
	uint8		nulls;
} PageDoc;

typedef struct BuildState
{
	Relation	index;
	MemoryContext cxt;
	MemoryContext tmpcxt;
	SiftAnalyzer *an;
	SiftInvBuf *inv;
	Oid			attr_types[SIFT_ATTR_MAXCOLS];
	uint16		attr_layout;
	SiftUniqueBuild *uniq;	/* serial unique build */
	SiftSpool  *unique_keys[UNIQUE_PARTITIONS];
	Size		budget;
	Size		page_text;		/* bytes of text of a heap page held before they are analyzed (see page_text_max) */
	Size		small_doc;		/* docs of fewer bytes of text always fit the buffer that is not full */
	SiftWriteTarget *wt;
	SiftScoreRef ref;
	/* docs of the current heap page, sorted by offset before analysis */
	BlockNumber page;
	PageDoc    *docs;
	int			ndocs;
	int			maxdocs;
	StringInfoData text;
	/* forced segment boundaries (build_segments) */
	BlockNumber *bounds;
	int			nbounds;
	int			nextbound;
	/* runs of the current segment */
	SiftRun   **runs;
	int			nruns;
	int			maxruns;
	SiftSegEntry *segs;			/* the entries written so far: segcap of them are allocated */
	int			nsegs;
	int			segcap;
	double		indexed;
	uint32		analyzer_hash;
	char		analyzer_config[SIFT_TSCONFIG_BYTES];	/* the stemmer's text search configuration, for the metapage */
	bool		positions;
	bool		f21;			/* Format 2.1 64-bit BM25 snapshot captured at CREATE INDEX */
	/* The parallel participants share the runs and the merge plan. */
	struct SiftBuildShared *shared;
	RunHome		home;
	Size		run_used;
	uint64		write_docs;
	uint64		write_blocks;
	/* progress (pg_stat_progress_create_index): the phase, docs reported, scan done, docs of the segments written */
	int			phase;
	double		reported;
	bool		scanned;
	uint64		written;
} BuildState;

/*
 * Every participant scans its share of a parallel heap scan (ascending keys,
 * interleaved with the others') into sorted runs. The runs are shared in DSM
 * or a fileset. The leader writes documents while the participants encode terms.
 */
#define SCAN_OF(shared)	((ParallelTableScanDesc) ((char *) (shared) + BUFFERALIGN(sizeof(SiftBuildShared))))

/* The segment of a group of runs, written in ranges of its terms: the plan the leader publishes and the ranges the participants take */
typedef struct SiftBuildRanges
{
	ConditionVariable cv;
	int			nscanned;			/* workers that handed their runs over */
	int			gen;				/* the group of the plan, from 1 */
	bool		closed;				/* no more groups */
	int			nruns;
	struct
	{
		int			worker;
		int			id;
		uint64		trailer;
		Size		bytes;
		Size		offset;
	}			run[MAX_MERGE_FANIN];
	int			nsegs;				/* a merge of segments (merge_ranges.c) has these, and no runs */
	SiftSegEntry seg[MAX_MERGE_FANIN];
	SiftScoreRef ref;				/* with the average length of the group's docs */
	int			nranges;
	SiftTermCut cut[MAX_RANGES - 1];	/* range i has the terms from cut i - 1 up to cut i */
	int			next;				/* the next range to take */
	bool		external_fst;
	bool		fst_claimed;
	bool		fst_finished;
	SiftSpoolRef fst;
	uint64		fst_estimate;
	struct
	{
		bool		fin;			/* written */
		SiftSpoolRef post;
		SiftSpoolRef ent;
		uint64		nterms;
	}			range[MAX_RANGES];
} SiftBuildRanges;

typedef struct SiftBuildShared
{
	SiftParCommon common;
	int			nparticipants;
	Size		budget;				/* per participant, scan */
	Size		run_offset;
	Size		run_capacity;
	Size		spool_offset;
	Size		unique_offset;
	Size		unique_budget;		/* one handoff sort; the scan context is already freed */
	Size		handoff_budget;	/* leader INCLUDE / post-scan private reserve */
	Size		part_live[UNIQUE_PARTITIONS];
	Size		spool_live;
	int		unique_partitions;
	int		unique_sources;
	int		unique_next;
	int		unique_done;
	SharedFileSet fileset;
	slock_t		mutex;				/* also guards the counters of ranges (the plan itself is read after gen) */
	double		reltuples;
	double		indexed;
	int			peak_kb;			/* the most memory a participant allocated (SIFT_TESTING) */
	bool		f21;				/* Format 2.1 64-bit BM25 enabled for this build/merge */
	SiftBuildRanges ranges;
	/* the parallel table scan descriptor follows */
} SiftBuildShared;

typedef struct SiftBuildRun
{
	Size		offset;
	Size		next;
	int			id;
	Size		bytes;
	uint64		ndocs;
	uint64		sum_dl;
	uint64		trailer;
	uint64		maxdf;
	uint64		maxblob;
	uint64		dict;
	uint64		sum_fdl[SIFT_MAX_FIELDS];
} SiftBuildRun;

typedef struct SiftBuildPart
{
	int			nruns;
	bool		files;
	Size		first;
} SiftBuildPart;

static inline uint8 *
sift_build_run_memory(SiftBuildShared *shared, int worker)
{
	return (uint8 *) shared + shared->run_offset + worker * shared->run_capacity;
}

/* Ranges are cut from volumes of this many bytes up, as many as four to a participant, so that one that is slower does not hold the others */
#define RANGE_BYTES		(512 * 1024)
#define RANGES_PER_PARTICIPANT	4

/* Subphases of the build, named by sift_ambuildphasename */
#define PHASE_SCAN		2
#define PHASE_SPILL		3
#define PHASE_MERGE		4
#define PHASE_WRITE		5
#define PHASE_WRITE_PROGRESS	6
#define PHASE_ATTR_SOURCE	7
#define PHASE_FST_PROGRESS	8
#define PHASE_MERGE_PROGRESS	9
#define PHASE_MERGE_DONE	10
#define PROGRESS_DOCS	1024		/* docs analyzed between two reports of the scan */

#ifdef SIFT_TESTING
extern void mem_watch(MemoryContext cxt);
extern void sift_test_phase_wait(int phase);
#define TEST_PHASE_GATE(phase)	sift_test_phase_wait(phase)
#else
#define TEST_PHASE_GATE(phase)	((void) 0)
#endif

/* build_ranges.c */
extern SiftSpoolArena *sift_build_spool_arena(SiftBuildShared *shared);
extern SiftSpoolRef sift_build_spool_export(SiftSpool *sp);
extern void sift_build_spool_delete(SiftBuildShared *shared, const char *name, SiftSpoolRef ref);
extern void sift_ranges_wait_scanned(SiftBuildShared *shared, int nworkers);
extern void sift_ranges_worker(SiftBuildShared *shared, Relation heap, Relation index);
extern void sift_ranges_check_unique(SiftBuildShared *shared, Relation heap, Relation index, int sources);
extern void sift_build_unique_partition(SiftBuildShared *shared, Relation heap, Relation index, int partition);
extern void sift_ranges_publish(SiftBuildShared *shared, int ncuts);
extern void sift_ranges_stitch(SiftBuildShared *shared, Relation index, SiftSegmentWriter *sw, SiftSegEntry *entry);
extern bool sift_ranges_write(BuildState *bs, SiftRun **runs, int nruns, uint64 gen, SiftSegEntry *entry);
extern void sift_ranges_close(SiftBuildShared *shared);


extern void progress_phase(BuildState *bs, int phase);
extern void progress_docs(BuildState *bs, bool all);
extern void progress_segment(void *arg, uint64 docs);
extern void spill(BuildState *bs);
extern void end_segment(BuildState *bs);
extern void check_order(BuildState *bs, ItemPointer tid);
extern void flush_page(BuildState *bs);
extern Size page_text_max(const BuildState *bs);
extern uint16 sift_build_attr_layout(Relation index, Oid *types);
extern void sift_build_attr_capture(const BuildState *bs, PageDoc *doc, const Datum *values, const bool *isnull);

/* Analyzes a doc into the buffer, which is spilled first when a large doc does not fit it */
static inline void
analyze_doc(BuildState *bs, PageDoc *doc, const char *text)
{
	SiftTermFreq *terms;
	uint32		dl;
	int			n = sift_analyze_doc(bs->an, text, doc->len, &terms, &dl);

	if (doc->keyed)
		n = sift_bm25_unique_terms(bs->an, terms, n, doc->key, &dl, &terms);
	if (doc->len >= bs->small_doc && !sift_inv_empty(bs->inv) && !sift_inv_fits(bs->inv, n, doc->len))
		spill(bs);
	bs->indexed++;
	if (sift_inv_add_attrs(bs->inv, &doc->tid, terms, n, dl, doc->attrs, doc->nulls))
		spill(bs);
}

#endif
