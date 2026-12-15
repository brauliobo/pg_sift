/*
 * bm25/runs/segs.c - the cuts and the range writes read from segments
 * a run made from a segment
 * the dump of a segment into a run
 */
#include "core/host.h"
#include "bm25/runs/int.h"
#include "core/memtrack.h"

/*
 * bm25/runs/runs.c - the sorted runs and their merge into segments (bm25/runs.h). Portable: a run is a
 * BufFile, the merge a binary heap over their readers, the output the segment writer.
 */

#define ULL(x)			((unsigned long long) (x))

static void
read_plan_edge(SiftSegReadPlan *plan, uint64 edge)
{
	int		i = plan->nedges++;

	for (; i > 0 && plan->edges[i - 1] > edge; i--)
		plan->edges[i] = plan->edges[i - 1];
	plan->edges[i] = edge;
}

/* An input starts when the merge reaches its first SB. Starts precede ends of the same SB. */
void
sift_seg_read_plan_add(SiftSegReadPlan *plan, const SiftSegEntry *seg)
{
	int		active = 0;

	read_plan_edge(plan, (uint64) seg->sb_lo * 2);
	read_plan_edge(plan, (uint64) seg->sb_hi * 2 + 1);
	for (int i = 0; i < plan->nedges; i++)
	{
		active += plan->edges[i] & 1 ? -1 : 1;
		plan->depth = Max(plan->depth, active);
	}
	plan->inputs += sift_seg_input_bytes();
}

/* What the inputs hold while they read terms: each reader its term, and one the SB whose docs it decodes */
static Size
read_plan_term_bytes(const SiftSegReadPlan *plan)
{
	return plan->inputs + plan->depth * sift_seg_term_bytes() + sift_seg_sb_bytes();
}

/* ... and the most they hold, as each reader of the docs holds its SB */
static Size
read_plan_bytes(const SiftSegReadPlan *plan)
{
	return plan->inputs + plan->depth * Max(sift_seg_term_bytes(), sift_seg_sb_bytes()) + sift_seg_sb_bytes();
}

/* Leave a quarter of the readers' share for decoded documents. */
static Size
read_plan_room(Size reader)
{
	return reader - reader / 4;
}

/* The documents decoded for the terms take what the readers of terms leave of the readers' share: at least the quarter the plan leaves, at most half */
static Size
read_plan_docs(const SiftSegReadPlan *plan, Size reader)
{
	return Min(reader / 2, reader - Min(read_plan_term_bytes(plan), read_plan_room(reader)));
}

bool
sift_seg_read_plan_fits(const SiftSegReadPlan *plan, Size budget)
{
	Size		reader = sift_merge_reader_bytes(budget);

	return plan->inputs <= reader / 4 && read_plan_bytes(plan) <= read_plan_room(reader);
}

int
sift_seg_read_plan_admit(const SiftSegEntry *segs, int n, int max_workers,
						 Size (*budget_for) (int nparticipants),
						 int *out_workers, bool *out_stream)
{
	SiftSegReadPlan full = {0};

	if (n <= 0)
	{
		*out_workers = 0;
		*out_stream = false;
		return 0;
	}
	for (int i = 0; i < n; i++)
		sift_seg_read_plan_add(&full, &segs[i]);
	for (int w = Max(max_workers, 0); w >= 0; w--)
	{
		if (sift_seg_read_plan_fits(&full, budget_for(w + 1)))
		{
			*out_workers = w;
			*out_stream = false;
			return n;
		}
	}
	/* Full fan-in doesn't fit even serially: reduce fan-in, keeping parallel workers when a smaller group fits. */
	for (int w = Max(max_workers, 0); w >= 0; w--)
	{
		Size		budget = budget_for(w + 1);
		SiftSegReadPlan plan = {0};
		int			k = 0;

		for (; k < n; k++)
		{
			sift_seg_read_plan_add(&plan, &segs[k]);
			if (!sift_seg_read_plan_fits(&plan, budget))
				break;
		}
		if (k >= Min(n, 2))
		{
			*out_workers = w;
			*out_stream = false;
			return k;
		}
	}
	*out_workers = 0;
	*out_stream = true;
	return Min(n, 2);
}

/*
 * The input segments of a merge read directly: a reader of each is a RunReader with a cursor in place of a run file, so that the merge of
 * docs and terms is the one of runs. The segments have a live doc each (sift_seg_live_stats).
 */
static RunReader *
open_seg_readers(SiftSegment **segs, int nsegs, Size budget, bool terms, const SiftTermCut *lo, bool *positions)
{
	RunReader  *rd = palloc0(nsegs * sizeof(RunReader));
	SiftSegReaders *readers = NULL;

	if (terms)
	{
		SiftSegReadPlan plan = {0};
		Size		reader = sift_merge_reader_bytes(budget);

		for (int i = 0; i < nsegs; i++)
			sift_seg_read_plan_add(&plan, &segs[i]->entry);
		readers = sift_seg_readers(read_plan_docs(&plan, reader), plan.depth);
	}

	*positions = true;
	for (int i = 0; i < nsegs; i++)
	{
		rd[i].idx = i;
		rd[i].klo = Max(segs[i]->first_live, (SiftKey) segs[i]->hdr->sb_lo * SIFT_SB_PAGES << 16);
		rd[i].khi = (((SiftKey) segs[i]->hdr->sb_hi + 1) * SIFT_SB_PAGES << 16) - 1;
		rd[i].sc = sift_seg_cursor(segs[i], readers, lo ? lo->term : NULL, lo ? lo->len : 0);
		rd[i].nf = sift_seg_cursor_nfields(rd[i].sc);
		rd[i].haspos = (segs[i]->entry.flags & SIFT_SEG_POSITIONS) != 0;
		*positions &= rd[i].haspos;
		if (terms)
			runs_reader_next_term(&rd[i]);
	}
	return rd;
}

static void
close_seg_readers(RunReader *rd, int nsegs)
{
	for (int i = 0; i < nsegs; i++)
		sift_seg_cursor_close(rd[i].sc);
}

/* A term of a segment costs about this many bytes of its postings */
#define TERM_COST		32

#define SEG_SAMPLES		256

typedef struct SegSamples
{
	RunSample  *all;
	int			n;
	int			cap;
	uint64		terms;			/* from the last sample to the next */
} SegSamples;

static void
seg_sample(void *arg, const char *term, int len, uint64 post_off, uint64 nterms)
{
	SegSamples *ss = arg;
	char	   *copy = palloc(len);

	if (ss->n > 0)
		ss->all[ss->n - 1].vol = post_off - ss->all[ss->n - 1].off + ss->terms * TERM_COST;
	if (ss->n == ss->cap)
	{
		ss->cap = Max(16, ss->cap * 2);
		SIFT_REGROW(ss->all, ss->cap * sizeof(RunSample));
	}
	memcpy(copy, term, len);
	ss->all[ss->n++] = (RunSample) {.off = post_off,.len = len,.term = copy};
	ss->terms = nterms;
}

int
sift_segs_cuts(SiftSegment **segs, int nsegs, uint64 min_bytes, int target, SiftTermCut *cuts)
{
	MemoryContext cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift segment cuts");
	MemoryContext old = MemoryContextSwitchTo(cxt);
	SegSamples	ss = {0};
	RunSample  *all = NULL;
	int			nall = 0,
				cap = 0,
				ncuts;

	for (int i = 0; i < nsegs; i++)
	{
		const SiftSectionRef *post = &segs[i]->hdr->sections[SIFT_SEC_POSTINGS];
		int			first = nall;

		ss.n = ss.cap = 0;
		ss.all = NULL;
		sift_dict_samples(segs[i]->dict, SEG_SAMPLES, seg_sample, &ss);
		if (ss.n > 0)
			ss.all[ss.n - 1].vol = Max(post->off + post->len, ss.all[ss.n - 1].off) - ss.all[ss.n - 1].off + ss.terms * TERM_COST;
		if (nall + ss.n > cap)
		{
			cap = Max(64, Max(2 * cap, nall + ss.n));
			SIFT_REGROW(all, (Size) cap * sizeof(RunSample));
		}
		if (ss.n > 0)
			memcpy(all + first, ss.all, ss.n * sizeof(RunSample));
		nall += ss.n;
	}
	ncuts = runs_choose_cuts(all, nall, min_bytes, target, cuts);
	MEM_SAMPLE();
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
	return ncuts;
}

SiftSegmentWriter *
sift_segs_write_docs(SiftSegment **segs, int nsegs, Size budget, SiftWriteTarget *wt, uint64 gen, const SiftScoreRef *ref, MemoryContext mcxt)
{
	MemoryContext cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift segment docs");
	MemoryContext old = MemoryContextSwitchTo(cxt);
	MergeOut	mo = {0};
	bool		positions;
	RunReader  *rd = open_seg_readers(segs, nsegs, budget, false, NULL, &positions);

	mo.sw = runs_segw_begin(wt, gen, ref, mcxt, positions, rd[0].nf, 0, budget, NULL);
	runs_merge_docs(&mo, rd, nsegs);
	MEM_SAMPLE();
	close_seg_readers(rd, nsegs);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
	sift_segw_finish_docs(mo.sw);
	return mo.sw;
}

void
sift_segs_write_range(SiftSegment **segs, int nsegs, Size budget, const SiftTermCut *lo, const SiftTermCut *hi, SiftSegmentWriter *rw)
{
	MemoryContext cxt = AllocSetContextCreate(CurrentMemoryContext, "sift segment range", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(cxt);
	MergeOut	mo = {.sw = rw,.budget = budget};
	bool		positions;
	RunReader  *rd = open_seg_readers(segs, nsegs, budget, true, lo, &positions);

	runs_merge_terms(rd, nsegs, positions, &mo, hi);
	MEM_SAMPLE();
	close_seg_readers(rd, nsegs);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
}

void
sift_segs_write(SiftSegment **segs, int nsegs, Size budget, SiftWriteTarget *wt, uint64 gen, const SiftScoreRef *ref, SiftSegEntry *entry)
{
	MemoryContext cxt = AllocSetContextCreate(CurrentMemoryContext, "sift segment write", ALLOCSET_SMALL_SIZES);
	SiftSegmentWriter *sw = sift_segs_write_docs(segs, nsegs, budget, wt, gen, ref, cxt);

	sift_segw_spool(sw, sift_merge_term_bytes(sift_merge_writer_bytes(budget)));
	sift_segs_write_range(segs, nsegs, budget, NULL, NULL, sw);
	sift_segw_finish(sw, entry);
	MemoryContextDelete(cxt);
}

typedef struct DumpState
{
	RunIO		io;
	SiftKey		prev;
	uint64		ndocs;
	int			nf;
	SiftRun    *run;
} DumpState;

static void
dump_docs(void *arg, const SiftKey *keys, const uint16 *dl, const uint16 *fdl, int n)
{
	DumpState  *ds = arg;

	for (int i = 0; i < n; ds->prev = keys[i++])
	{
		io_varint(&ds->io, keys[i] - ds->prev);
		io_varint(&ds->io, dl[i]);
		for (int f = 0; f < ds->nf; f++)
			io_varint(&ds->io, fdl[i * ds->nf + f]);
	}
	ds->ndocs -= n;
}

static void
dump_term(void *arg, const char *term, int len, const SiftTermInfo *info)
{
	DumpState  *ds = arg;
	bool		haspos = (info->flags & SIFT_TERM_POS) != 0;

	io_varint(&ds->io, len);
	io_put(&ds->io, term, len);
	io_varint(&ds->io, info->df);
	io_varint(&ds->io, haspos);
	ds->prev = 0;
	runs_run_note_term(ds->run, len, info->df, haspos ? info->pos_len : 0);
}

static void
dump_postings(void *arg, const SiftKey *keys, const uint8 *tf, const uint16 *dl, const uint8 *pos, const uint32 *poslen,
			  int n)
{
	DumpState  *ds = arg;

	for (int j = 0; j < n; ds->prev = keys[j++])
	{
		io_varint(&ds->io, (keys[j] - ds->prev) << 1 | (tf[j] > 1));
		if (tf[j] > 1)
			io_put(&ds->io, &tf[j], 1);
		io_varint(&ds->io, dl[j]);
		if (pos)
		{
			io_put(&ds->io, pos, poslen[j]);
			pos += poslen[j];
		}
	}
}

SiftRun *
sift_run_from_segment(SiftSegment *seg, const SiftScoreRef *ref, MemoryContext mcxt)
{
	uint64		ndocs = sift_seg_live_docs(seg);
	SiftRun    *run;
	DumpState	ds = {.ndocs = ndocs,.nf = sift_seg_index_nfields(seg)};
	MemoryContext old;

	Size		budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);

	if (ndocs == 0)
		return NULL;
	old = MemoryContextSwitchTo(mcxt);
	run = run_new(mcxt, NULL, NULL, 0, 0, ds.nf);
	ds.io.spool = run_open_write(run);
	ds.run = run;
	ds.io.cap = Min(IO_BUF, Max((Size) BLCKSZ, budget / 16));
	ds.io.buf = palloc(ds.io.cap);
	run->ndocs = ndocs;
	io_varint(&ds.io, ndocs);
	io_varint(&ds.io, (seg->entry.flags & SIFT_SEG_POSITIONS) != 0);
	io_varint(&ds.io, ds.nf);
	io_varint(&ds.io, 0);
	sift_seg_stream(seg, budget / 2, &(SiftSegSink) {dump_docs, dump_term, dump_postings, true}, &ds);
	SIFT_INVARIANT(ds.ndocs == 0, "sift: segment %llu lists %llu live docs but streamed another number", ULL(seg->entry.gen), ULL(ndocs));
	io_varint(&ds.io, 0);
	io_flush(&ds.io);
	sift_spool_rewind(run->spool);
	pfree(ds.io.buf);
	MemoryContextSwitchTo(old);
	return run;
}
