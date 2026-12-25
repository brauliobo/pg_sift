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

typedef struct BuildText
{
	BufFile *file;
	char *buf;
	int cap;
	int len;
} BuildText;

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
	MemoryContext scancxt;
	MemoryContext anctx;
	MemoryContext tmpcxt;
	MemoryContext streamcxt;
	SiftAnalyzerConfig cfg;
	SiftDocKeys keys;
	SiftAnalyzer *an;
	SiftInvBuf *inv;
	Oid			attr_types[SIFT_ATTR_MAXCOLS];
	uint16		attr_layout;
	SiftUniqueBuild *uniq;	/* serial unique build */
	SiftSpool  *unique_keys[UNIQUE_PARTITIONS];
	Size		budget;
	Size		scan_budget;
	Size		key_space;
	Size		page_text;		/* bytes of text of a heap page held before they are analyzed (see page_text_max) */
	SiftWriteTarget *wt;
	SiftScoreRef ref;
	/* docs of the current heap page, sorted by offset before analysis */
	BlockNumber page;
	PageDoc    *docs;
	int			ndocs;
	int			maxdocs;
	char	   *text;
	Size		text_len;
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
	ParallelContext *pcxt;
	RunHome		home;
	uint64		write_docs;
	uint64		write_blocks;
	/* progress (pg_stat_progress_create_index): the phase, docs reported, scan done, docs of the segments written */
	int			phase;
	double		reported;
	bool		scanned;
	uint64		written;
	Size		scan_bytes;
	uint64		spills;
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
	int			gen;				/* the group of the plan, from 1 */
	bool		closed;				/* no more groups */
	int			nruns;
	struct
	{
		int			worker;
		int			id;
		SiftSpoolRef storage;
	}			run[MAX_MERGE_FANIN];
	SiftSpoolRef starts;
	int			nsegs;				/* a merge of segments (merge_ranges.c) has these, and no runs */
	SiftSegEntry seg[MAX_MERGE_FANIN];
	SiftScoreRef ref;				/* with the average length of the group's docs */
	int			nranges;
	SiftTermCut cut[MAX_RANGES - 1];	/* range i has the terms from cut i - 1 up to cut i */
	int			next;				/* the next range to take */
	int			writers;			/* the workers that write ranges: the first ones, as many as the memory of the others admits */
	bool		stream;			/* they send the ranges to the leader instead of spooling them */
	int			stream_done;
	Size		writer_mem;		/* what a range writer holds; the leader writes ranges too while its budget has it */
	bool		external_fst;
	bool		fst_claimed;
	bool		fst_finished;
	SiftSpoolRef fst;
	uint64		fst_estimate;
	struct
	{
		bool		fin;			/* written */
		bool		ent_read;
		SiftSpoolRef post;
		SiftSpoolRef ent;
		uint64		nterms;
#ifdef SIFT_TESTING
		uint64		worker_postings;
		Size		start_bytes;
#endif
	}			range[MAX_RANGES];
} SiftBuildRanges;

typedef struct SiftBuildShared
{
	SiftParCommon common;
	int			nparticipants;
	Size		budget;				/* per participant, inverted buffer and run processing */
	Size		scan_budget;		/* per participant, including scan scratch */
	Size		spool_offset;
	Size		queue_offset;
	Size		resident_budget;
	Size		unique_offset;
#ifdef SIFT_TESTING
	Size		part_live_offset;
	Size		parts_live;
#endif
	int		unique_partitions;
	int		unique_sources;
	int		unique_next;
	int		unique_done;
	SharedFileSet fileset;
	slock_t		mutex;				/* also guards the counters of ranges (the plan itself is read after gen) */
	double		reltuples;
	double		indexed;
	ConditionVariable scan_cv;
	int			nscanned;			/* workers that handed their runs over */
	int			peak_kb;			/* the most memory a participant allocated (SIFT_TESTING) */
	bool		f21;				/* Format 2.1 64-bit BM25 enabled for this build/merge */
	SiftBuildRanges ranges;
	/* the parallel table scan descriptor follows */
} SiftBuildShared;

typedef struct SiftBuildRun
{
	SiftSpoolRef storage;
	int			id;
	int			nfields;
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
	SiftSpoolRef runs;
} SiftBuildPart;

/* Ranges are cut from volumes of this many bytes up, as many as four to a participant, so that one that is slower does not hold the others */
#define RANGE_QUEUE_BYTES (8 * 1024)
#define RANGE_BYTES		(512 * 1024)
#define RANGES_PER_PARTICIPANT	4

/* Subphases of the build, named by sift_ambuildphasename */
#define PHASE_SCAN		2
#define PHASE_SPILL		3
#define PHASE_MERGE		4
#define PHASE_WRITE		5
#define PROGRESS_DOCS	1024		/* docs analyzed between two reports of the scan */

#ifdef SIFT_TESTING
extern void mem_watch(MemoryContext cxt);
extern void mem_track(SiftBuildShared *shared, int slot);
extern void mem_clear(void);
struct SiftMemTracker;
extern void mem_watch_tracker(struct SiftMemTracker *tracker);
#define TEST_PHASE_GATE(phase)	sift_test_phase_wait(phase)

static inline bool
sift_test_merge_participant(void)
{
	return sift_test_fail_who == 0 || sift_test_fail_who == (IsParallelWorker() ? 2 : 1);
}
#else
#define TEST_PHASE_GATE(phase)	((void) 0)
#endif

/* build_ranges.c */
extern SiftSpoolArena *sift_build_spool_arena(SiftBuildShared *shared);
extern void sift_ranges_worker(SiftBuildShared *shared, Relation heap, Relation index, dsm_segment *seg);
extern void sift_ranges_check_unique(SiftBuildShared *shared, Relation heap, Relation index, int sources);
extern void sift_build_unique_partition(SiftBuildShared *shared, Relation heap, Relation index, int partition);
extern void sift_ranges_publish(SiftBuildShared *shared, int ncuts, int writers, bool stream);
extern void sift_ranges_stitch(SiftBuildShared *shared, Relation index, SiftSegmentWriter *sw, SiftSegEntry *entry);
extern bool sift_ranges_write(BuildState *bs, SiftRun **runs, int nruns, bool spool, uint64 gen, SiftSegEntry *entry);
extern void sift_ranges_close(SiftBuildShared *shared);


extern void progress_phase(BuildState *bs, int phase);
extern void progress_docs(BuildState *bs, bool all);
extern void progress_segment(void *arg, uint64 docs);
extern void spill(BuildState *bs);
extern void end_segment(BuildState *bs);
extern void check_order(BuildState *bs, ItemPointer tid);
extern void flush_page(BuildState *bs);
extern SiftRun *sift_build_document_run(BuildState *bs, PageDoc *doc, const BuildText *source,
									   const Datum *values, const bool *isnull);
extern uint32 sift_build_text(BuildState *bs, const BuildText *source, const Datum *values,
							 const bool *isnull, SiftTermEmit emit, void *arg);
extern struct varlena *sift_build_datum(Datum value);
extern void sift_build_varlena(BuildText *out, struct varlena *datum);
extern void sift_build_text_write(BuildText *out, const void *src, int len);
extern Size sift_build_key_space(Relation index);
extern void sift_build_key_text(BuildState *bs, BuildText *out, const Datum *values, const bool *isnull);
extern Size sift_build_document_space(void);
extern Size build_scan_left(BuildState *bs);
extern bool build_key_room(BuildState *bs, Size needed);
extern void build_add_run(BuildState *bs, SiftRun *run);
extern void build_analyzer_reset(BuildState *bs);
extern void analyze_doc(BuildState *bs, PageDoc *doc, const char *text);
extern void build_stream_doc(BuildState *bs, PageDoc *doc, const BuildText *source, const Datum *values, const bool *isnull);

#define BUILD_SMALL_SCAN	((Size) 1 << 20)

/* The scan memory of the whole build: the participants together */
static inline Size
build_scan_total(const BuildState *bs)
{
	return bs->scan_budget * (bs->shared ? bs->shared->nparticipants : 1);
}

/* The docs of a segment the build writes within its scan memory: unlimited once that is past BUILD_SMALL_SCAN */
static inline uint64
build_group_docs(const BuildState *bs)
{
	Size scan = build_scan_total(bs);

	return scan <= BUILD_SMALL_SCAN ? scan / 64 : PG_UINT64_MAX;
}
extern uint16 sift_build_attr_layout(Relation index, Oid *types);
extern void sift_build_attr_capture(const BuildState *bs, PageDoc *doc, const Datum *values, const bool *isnull);

typedef struct SegLimits
{
	uint64		docs;
	uint64		df;
	uint64		blob;
	uint64		dict;
} SegLimits;

typedef struct SiftBuildRunMetric
{
	uint64		ndocs;
	uint64		maxdf;
	uint64		maxblob;
	uint64		dict;
	int32		level;
	int32		_pad;
} SiftBuildRunMetric;

extern int	sift_rs_runs_group_ends(const SiftBuildRunMetric *runs, int nruns, const SegLimits *lim, int *ends);

#endif
