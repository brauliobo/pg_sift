/*
 * bm25/runs/int.h - what the files of the sorted runs share
 * the statics one file calls from another
 */
#ifndef SIFT_BM25_RUNS_PRIV_H
#define SIFT_BM25_RUNS_PRIV_H

#include "bm25/runs_int.h"

/* Merge input: one run positioned on a term */
typedef struct RunReader
{
	RunIO		io;
	int			idx;
	char		term[SIFT_MAX_TERM_BYTES];
	int			len;			/* 0 at end */
	uint64		df;
	bool		haspos;			/* the run holds position records */
	bool		thaspos;		/* ... for the current term */
	/* docs */
	uint64		dleft;
	SiftKey		dkey;
	uint16		ddl;
	int			nf;				/* fields whose lengths the docs carry */
	uint16		dfdl[SIFT_MAX_FIELDS];
	uint16		attr_layout;
	int64		attrs[SIFT_ATTR_MAXCOLS];
	uint8		nulls;
	/* postings of the current term */
	uint64		pleft;
	SiftKey		pkey;
	uint8		ptf;
	uint16		pdl;
	uint8	   *prec;			/* position record of the current posting */
	uint32		prlen;
	uint64		pos_value;
	uint64		pos_left;
	int			pos_shift;
	bool		pos_header;
	bool		pos_count;
	SiftSegCursor *sc;			/* the reader of a segment, not of a run: its live docs and postings */
	SiftKey		klo;			/* the keys it can hold (a segment's SBs; all for a run) */
	SiftKey		khi;
} RunReader;

/* Where a merge writes: a segment, or a run (the format of spill_to) that a later merge reads */
typedef struct MergeOut
{
	SiftSegmentWriter *sw;
	Size		budget;
	SiftRun    *run;			/* the run that is written, when there is no sw */
	RunIO		io;
	SiftKey		prev;
	RunHome    *home;
} MergeOut;

/* The samples of a run (see run_sample), read through the reader's file: where its terms end, and the sample at index i starts and stops */
typedef struct RunSample
{
	uint64		off;			/* physical file offset of chunk start (or byte offset when !lz4) */
	uint64		vol;			/* uncompressed bytes up to the next sample, or the end of the terms */
	int			len;
	const char *term;
} RunSample;

extern void	runs_run_note_term(SiftRun *run, int len, uint64 df, uint64 posbytes);

extern SiftSpool *runs_run_open(SiftRun *run);

extern void	runs_run_release(SiftRun *run);

extern void	runs_reader_next_term(RunReader *rd);

extern void	runs_merge_docs(MergeOut *mo, RunReader *rd, int nruns);

extern bool	runs_post_next(RunReader *rd);
extern Size runs_post_read(void *arg, uint8 *dst, Size cap);

extern RunReader *	runs_open_readers(SiftRun **runs, int nruns, Size budget, bool *positions, uint64 *ndocs);

extern void	runs_merge_terms(RunReader *rd, int nruns, bool positions, MergeOut *mo, const SiftTermCut *hi);

extern void	runs_merge_readers(RunReader *rd, int nruns, bool positions, MergeOut *mo);

extern SiftSegmentWriter *	runs_segw_begin(SiftWriteTarget *wt, uint64 gen, const SiftScoreRef *ref, MemoryContext mcxt, bool positions, int nfields, uint16 attr_layout, Size budget, SiftSpoolArena *arena);

extern int	runs_choose_cuts(RunSample *all, int nall, uint64 min_bytes, int target, SiftTermCut *cuts);


#endif