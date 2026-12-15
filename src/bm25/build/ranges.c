/*
 * bm25/build/ranges.c - the leader writes the documents, then appends the
 * posting ranges in term order. Resident runs send bounded chunks directly
 * to the leader. Disk-backed runs and merges of existing segments spool their
 * ranges so encoding can overlap stitching and building the dictionary.
 */
#include "bm25/build/int.h"
#include "core/bounds.h"
#include "core/spill_gate.h"
#include "bm25/dict/fst.h"
#include "core/meta_peek.h"

#include "storage/proc.h"
#include "storage/shm_mq.h"
#include "utils/wait_event.h"
#include "core/memtrack.h"

#ifdef SIFT_TESTING
int			sift_test_range_pieces = 0;
int			sift_test_build_worker_postings = 0;
#endif

static const char *
range_file(int gen, int range, char kind)
{
	static char name[48];

	snprintf(name, sizeof(name), "sift-range-%d-%d-%c", gen, range, kind);
	return name;
}

SiftSpoolArena *
sift_build_spool_arena(SiftBuildShared *shared)
{
	return shared->spool_offset ? (SiftSpoolArena *) ((char *) shared + shared->spool_offset) : NULL;
}

static void
wait_for(SiftBuildShared *shared, bool (*done) (SiftBuildShared *, int), int arg)
{
	ConditionVariablePrepareToSleep(&shared->ranges.cv);
	while (!done(shared, arg))
		ConditionVariableSleep(&shared->ranges.cv, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	ConditionVariableCancelSleep();
}

/* The runs of the plan, as this process opens them */
static SiftRun **
plan_runs(SiftBuildShared *shared)
{
	SiftBuildRanges *rg = &shared->ranges;
	SiftRun   **runs = palloc(rg->nruns * sizeof(SiftRun *));

	for (int i = 0; i < rg->nruns; i++)
	{
		runs[i] = palloc0(sizeof(SiftRun));
		runs[i]->fileset = &shared->fileset.fs;
		runs[i]->worker = rg->run[i].worker;
		runs[i]->id = rg->run[i].id;
		runs[i]->arena = sift_build_spool_arena(shared);
		runs[i]->storage = rg->run[i].storage;
	}
	return runs;
}

/* The terms from the cut before range i up to the cut after it, from the runs or the segments of the plan */
static void
write_terms(SiftBuildShared *shared, Relation index, int i, SiftSegmentWriter *rw, Size budget)
{
	sift_phase_visit(sift_resource_id(bm25_build_partition, write_terms_visits, count));
	SiftBuildRanges *rg = &shared->ranges;
	const SiftTermCut *lo = i > 0 ? &rg->cut[i - 1] : NULL,
			   *hi = i < rg->nranges - 1 ? &rg->cut[i] : NULL;

	if (rg->nsegs == 0)
	{
		SiftSpool  *offsets = sift_spool_open(sift_build_spool_arena(shared), &shared->fileset.fs,
											 range_file(rg->gen, 0, 's'), rg->starts);
		Size		bytes = rg->nruns * sizeof(uint64);
		uint64	   *starts = palloc(bytes);

		sift_spool_seek(offsets, i * bytes);
		sift_spool_read(offsets, starts, bytes);
		sift_spool_close(offsets);
#ifdef SIFT_TESTING
		rg->range[i].start_bytes = bytes;
#endif
		sift_runs_write_range(plan_runs(shared), rg->nruns, budget, starts, lo, hi, rw);
		return;
	}
	{
		SiftSegment *segs[MAX_MERGE_FANIN];

		for (int s = 0; s < rg->nsegs; s++)
			segs[s] = sift_seg_open_once(index, &rg->seg[s], CurrentMemoryContext);
		sift_segs_write_range(segs, rg->nsegs, budget, lo, hi, rw);
		for (int s = 0; s < rg->nsegs; s++)
			sift_seg_close(segs[s]);
	}
}

/* Range i of the plan of group gen, which this process has taken: its blobs and entries go to files of the fileset, which the leader adopts */
static void
write_one(SiftBuildShared *shared, Relation index, int gen, int i, Size budget)
{
	SiftBuildRanges *rg = &shared->ranges;
	MemoryContext cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift range");
	MemoryContext old = MemoryContextSwitchTo(cxt);
	SiftSpoolArena *arena = sift_build_spool_arena(shared);
	SiftSpool  *post = sift_spool_shared(arena, &shared->fileset.fs, range_file(gen, i, 'p'));
	SiftSpool  *ent = sift_spool_shared(arena, &shared->fileset.fs, range_file(gen, i, 'e'));
	SiftStreamWriter *sw = sift_sw_begin_spool(post);
	SiftSegmentWriter *rw = sift_segw_begin_range(sw, ent, &rg->ref, cxt, shared->f21);

	sift_segw_spool(rw, sift_merge_term_bytes(budget));
	/* the plan stays as it is until the ranges taken are done */
	write_terms(shared, index, i, rw, budget);
	rg->range[i].post = sift_spool_export(post);
	rg->range[i].ent = sift_spool_export(ent);
	SpinLockAcquire(&shared->mutex);
	rg->range[i].nterms = sift_segw_range_terms(rw);
#ifdef SIFT_TESTING
	if (rg->nsegs == 0 && IsParallelWorker())
		rg->range[i].worker_postings = sift_segw_range_postings(rw);
#endif
	rg->range[i].fin = true;
	SpinLockRelease(&shared->mutex);
	MEM_SAMPLE();
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
	MEM_SAMPLE();
	ConditionVariableBroadcast(&rg->cv);
}

/* Takes the next range of the plan of group gen; -1 when there is none */
static int
take_range(SiftBuildShared *shared, int gen)
{
	SiftBuildRanges *rg = &shared->ranges;
	int			i = -1;

#ifdef SIFT_TESTING
	/* Give ranges to the participants selected for cancellation regardless of scheduling. */
	if (sift_test_fail_merge > 0 && !sift_test_merge_participant())
		return -1;
#endif
	SpinLockAcquire(&shared->mutex);
	if (rg->gen == gen && rg->next < rg->nranges)
		i = rg->next++;
	SpinLockRelease(&shared->mutex);
	return i;
}

static bool range_fin(SiftBuildShared *shared, int i);

static void
close_entries(SiftBuildShared *shared, int gen, int i, SiftSpool *ent)
{
	SiftBuildRanges *rg = &shared->ranges;
	bool		last = true;

	sift_spool_close(ent);
	if (rg->external_fst)
	{
		SpinLockAcquire(&shared->mutex);
		last = rg->range[i].ent_read;
		rg->range[i].ent_read = true;
		SpinLockRelease(&shared->mutex);
	}
	if (last)
		sift_spool_delete(sift_build_spool_arena(shared), &shared->fileset.fs, range_file(gen, i, 'e'), rg->range[i].ent);
}

static bool
claim_fst(SiftBuildShared *shared, int gen)
{
	SiftBuildRanges *rg = &shared->ranges;
	bool		claimed = false;

	SpinLockAcquire(&shared->mutex);
	if (rg->gen == gen && rg->external_fst && !rg->fst_claimed)
	{
		rg->fst_claimed = true;
		claimed = true;
	}
	SpinLockRelease(&shared->mutex);
	return claimed;
}

static void
write_fst(SiftBuildShared *shared, int gen)
{
	SiftBuildRanges *rg = &shared->ranges;
	MemoryContext cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift range fst");
	MemoryContext old = MemoryContextSwitchTo(cxt);
	SiftSpoolArena *arena = sift_build_spool_arena(shared);
	SiftSpool  *out = sift_spool_shared(arena, &shared->fileset.fs, range_file(gen, 0, 'f'));
	SiftStreamWriter *sw = sift_sw_begin_spool(out);
	SiftFstBuilder *fst = sift_fst_builder_stream(sw);
	uint64		ordinal = 0;
	int			nranges;

	SpinLockAcquire(&shared->mutex);
	nranges = rg->gen == gen ? rg->nranges : 0;
	SpinLockRelease(&shared->mutex);
	for (int i = 0; i < nranges; i++)
	{
		SiftSpool  *ent;

		wait_for(shared, range_fin, i);
		ent = sift_spool_open(arena, &shared->fileset.fs, range_file(gen, i, 'e'), rg->range[i].ent);
		for (uint64 j = 0; j < rg->range[i].nterms; j++)
		{
			SiftTermInfo info;
			char		term[SIFT_MAX_TERM_BYTES];
			int			len = sift_segw_range_entry(ent, term, &info);

			sift_fst_builder_add(fst, term, len, ordinal++ / SIFT_DICT_BLOCK);
#ifdef SIFT_TESTING
			if (ordinal == 1)
				TEST_PHASE_GATE(SIFT_TEST_PHASE_BM25_FST_PROGRESS);
#endif
			if ((info.flags & (SIFT_TERM_INLINE | SIFT_TERM_POS)) == (SIFT_TERM_INLINE | SIFT_TERM_POS))
				sift_spool_skip(ent, info.pos_len);
			if ((j & 1023) == 0)
				CHECK_FOR_INTERRUPTS();
		}
		close_entries(shared, gen, i, ent);
	}
	rg->fst_estimate = sift_fst_builder_bytes(fst);
	sift_fst_builder_finish_stream(fst);
	rg->fst = sift_spool_export(out);
	MEM_SAMPLE();
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
	MEM_SAMPLE();
	SpinLockAcquire(&shared->mutex);
	rg->fst_finished = true;
	SpinLockRelease(&shared->mutex);
	ConditionVariableBroadcast(&rg->cv);
}

/* Writes ranges of group gen until none is left */
static void
write_ranges(SiftBuildShared *shared, Relation index, int gen)
{
	for (int i; (i = take_range(shared, gen)) >= 0;)
		write_one(shared, index, gen, i, shared->budget);
}

static bool
news(SiftBuildShared *shared, int seen)
{
	bool		ok;

	SpinLockAcquire(&shared->mutex);
	ok = shared->ranges.gen > seen || shared->ranges.closed;
	SpinLockRelease(&shared->mutex);
	return ok;
}

static bool
unique_ready(SiftBuildShared *shared, int unused)
{
	bool		ready;

	SpinLockAcquire(&shared->mutex);
	ready = shared->unique_sources > 0;
	SpinLockRelease(&shared->mutex);
	return ready;
}

static bool
unique_finished(SiftBuildShared *shared, int unused)
{
	bool		done;

	SpinLockAcquire(&shared->mutex);
	done = shared->unique_done == shared->unique_partitions;
	SpinLockRelease(&shared->mutex);
	return done;
}

static void
check_unique(SiftBuildShared *shared, Relation heap, Relation index)
{
	for (;;)
	{
		int			partition;

		SpinLockAcquire(&shared->mutex);
		partition = shared->unique_next++;
		SpinLockRelease(&shared->mutex);
		if (partition >= shared->unique_partitions)
			return;
		sift_build_unique_partition(shared, heap, index, partition);
		SpinLockAcquire(&shared->mutex);
		shared->unique_done++;
		SpinLockRelease(&shared->mutex);
		ConditionVariableBroadcast(&shared->ranges.cv);
	}
}

void
sift_ranges_check_unique(SiftBuildShared *shared, Relation heap, Relation index, int sources)
{
	SpinLockAcquire(&shared->mutex);
	shared->unique_sources = sources;
	SpinLockRelease(&shared->mutex);
	ConditionVariableBroadcast(&shared->ranges.cv);
	check_unique(shared, heap, index);
	wait_for(shared, unique_finished, 0);
}

#define RANGE_MESSAGE_BYTES (RANGE_QUEUE_BYTES / 2)

typedef struct RangeSend
{
	shm_mq_handle *mq;
	Size		used;
	char		buf[RANGE_MESSAGE_BYTES];
} RangeSend;

typedef struct RangeRecv
{
	shm_mq_handle *mq;
	Size		left;
	const char *at;
} RangeRecv;

static shm_mq *
range_queue(SiftBuildShared *shared, int worker)
{
	return (shm_mq *) ((char *) shared + shared->queue_offset + (Size) worker * RANGE_QUEUE_BYTES);
}

static void
send_chunk(RangeSend *send)
{
	if (shm_mq_send(send->mq, send->used, send->buf, false, true) != SHM_MQ_SUCCESS)
		ereport(ERROR, (errcode(ERRCODE_CONNECTION_FAILURE), errmsg("posting range receiver detached")));
	send->used = 0;
}

static void
send_bytes(void *arg, const void *data, Size len)
{
	RangeSend *send = arg;
	const char *src = data;

	while (len > 0)
	{
		Size		n = Min(len, sizeof(send->buf) - send->used);

		memcpy(send->buf + send->used, src, n);
		send->used += n;
		src += n;
		len -= n;
		if (send->used == sizeof(send->buf))
			send_chunk(send);
	}
}

static void
send_term(void *arg, const char *term, int len, const SiftTermInfo *info)
{
	RangeSend  *send = arg;
	uint8		bytes = len;

	send_bytes(send, &bytes, 1);
	send_bytes(send, term, len);
	send_bytes(send, info, sizeof(*info));
	if ((info->flags & (SIFT_TERM_INLINE | SIFT_TERM_POS)) == (SIFT_TERM_INLINE | SIFT_TERM_POS))
		send_bytes(send, info->inline_pos, info->pos_len);
}

static void
recv_bytes(void *arg, void *data, Size len)
{
	RangeRecv  *recv = arg;
	char	   *dst = data;

	while (len > 0)
	{
		Size		n;

		if (recv->left == 0)
		{
			void	   *chunk;

			CHECK_FOR_INTERRUPTS();
			if (shm_mq_receive(recv->mq, &recv->left, &chunk, false) != SHM_MQ_SUCCESS)
				ereport(ERROR, (errcode(ERRCODE_CONNECTION_FAILURE), errmsg("posting range sender detached")));
			recv->at = chunk;
		}
		n = Min(len, recv->left);
		memcpy(dst, recv->at, n);
		recv->at += n;
		recv->left -= n;
		dst += n;
		len -= n;
	}
}

/* Each worker owns every Nth range. Only bounded chunks can be ahead of the leader. */
static void
stream_ranges(SiftBuildShared *shared, Relation index, dsm_segment *seg)
{
	SiftBuildRanges *rg = &shared->ranges;
	int			worker = ParallelWorkerNumber;
	shm_mq	   *mq;
	RangeSend	send;

	mq = range_queue(shared, worker);
	shm_mq_set_sender(mq, MyProc);
	send = (RangeSend) {.mq = shm_mq_attach(mq, seg, NULL)};
	for (int i = worker; i < rg->nranges; i += rg->writers)
	{
		MemoryContext cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift resident range");
		MemoryContext old = MemoryContextSwitchTo(cxt);
		SiftStreamWriter *sw = sift_sw_begin_emit(send_bytes, &send);
		SiftSegmentWriter *rw = sift_segw_begin_emit(sw, send_term, &send, &rg->ref, cxt, shared->f21);

		write_terms(shared, index, i, rw, rg->writer_mem);
		send_bytes(&send, "", 1);
		if (send.used > 0)
			send_chunk(&send);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cxt);
		MEM_SAMPLE();
	}
	shm_mq_detach(send.mq);
	SpinLockAcquire(&shared->mutex);
	rg->stream_done++;
	SpinLockRelease(&shared->mutex);
	ConditionVariableBroadcast(&rg->cv);
}

static bool
streams_done(SiftBuildShared *shared, int workers)
{
	bool		done;

	SpinLockAcquire(&shared->mutex);
	done = shared->ranges.stream_done == workers;
	SpinLockRelease(&shared->mutex);
	return done;
}

static void
receive_ranges(SiftBuildShared *shared, RangeRecv *recv, SiftSegmentWriter *sw)
{
	SiftBuildRanges *rg = &shared->ranges;

	for (int i = 0; i < rg->nranges; i++)
	{
		RangeRecv  *r = &recv[i % rg->writers];
		uint8		len;

		recv_bytes(r, &len, 1);
		while (len > 0)
		{
			char		term[SIFT_MAX_TERM_BYTES];
			SiftTermInfo info;

			recv_bytes(r, term, len);
			recv_bytes(r, &info, sizeof(info));
			sift_segw_receive_term(sw, term, len, &info, recv_bytes, r);
#ifdef SIFT_TESTING
			sift_test_build_worker_postings = Min(INT_MAX, (uint64) sift_test_build_worker_postings + info.df);
#endif
			recv_bytes(r, &len, 1);
		}
	}
	wait_for(shared, streams_done, rg->writers);
	for (int w = 0; w < rg->writers; w++)
		shm_mq_detach(recv[w].mq);
}

/* A worker, its runs handed over (a worker of a merge has none): writes ranges of the groups the leader publishes, until it closes them */
void
sift_ranges_worker(SiftBuildShared *shared, Relation heap, Relation index, dsm_segment *seg)
{
	SiftBuildRanges *rg = &shared->ranges;
	int			seen = 0;

	if (shared->unique_partitions)
	{
		wait_for(shared, unique_ready, 0);
		check_unique(shared, heap, index);
	}
	for (;;)
	{
		int			gen;
		bool		writer, stream;

		wait_for(shared, news, seen);
		SpinLockAcquire(&shared->mutex);
		gen = rg->gen;
		writer = ParallelWorkerNumber < rg->writers;
		stream = rg->stream;
		SpinLockRelease(&shared->mutex);
		if (gen == seen)
			return;
		if (writer && stream)
			stream_ranges(shared, index, seg);
		else if (writer)
		{
			write_ranges(shared, index, gen);
			if (claim_fst(shared, gen))
				write_fst(shared, gen);
		}
		seen = gen;
	}
}

void
sift_ranges_close(SiftBuildShared *shared)
{
	SpinLockAcquire(&shared->mutex);
	shared->ranges.closed = true;
	SpinLockRelease(&shared->mutex);
	ConditionVariableBroadcast(&shared->ranges.cv);
}

static bool
range_fin(SiftBuildShared *shared, int i)
{
	bool		ok;

	SpinLockAcquire(&shared->mutex);
	ok = shared->ranges.range[i].fin;
	SpinLockRelease(&shared->mutex);
	return ok;
}

/* Appends the files of range i to the segment, and deletes them */
static void
stitch(SiftBuildShared *shared, SiftSegmentWriter *sw, int gen, int i)
{
	SiftBuildRanges *rg = &shared->ranges;
	SiftSpoolArena *arena = sift_build_spool_arena(shared);
	SiftSpool  *post = sift_spool_open(arena, &shared->fileset.fs, range_file(gen, i, 'p'), rg->range[i].post);
	SiftSpool  *ent = sift_spool_open(arena, &shared->fileset.fs, range_file(gen, i, 'e'), rg->range[i].ent);

	sift_segw_adopt_range(sw, post, ent, rg->range[i].nterms, &rg->ref);
#ifdef SIFT_TESTING
	sift_test_build_worker_postings = Min(INT_MAX, (uint64) sift_test_build_worker_postings + rg->range[i].worker_postings);
#endif
	MEM_SAMPLE();
	close_entries(shared, gen, i, ent);
	sift_spool_delete(arena, &shared->fileset.fs, range_file(gen, i, 'p'), rg->range[i].post);
}

/* Gives the plan, cut at ncuts terms, to the participants; the average length of the docs of the group is in rg->ref */
void
sift_ranges_publish(SiftBuildShared *shared, int ncuts, int writers, bool stream)
{
	SiftBuildRanges *rg = &shared->ranges;

	bool		fst = shared->f21;

#ifdef SIFT_TESTING
	if (sift_test_create_format1)
		fst = false;
	else if (sift_test_segfmt > 0)
		fst = Min(sift_test_segfmt, shared->f21 ? SIFT_SEGFMT_FMT11 : SIFT_WRITE_SEGFMT) >= SIFT_SEGFMT_F21;
#endif
	SpinLockAcquire(&shared->mutex);
	rg->gen++;
	rg->next = 0;
	rg->nranges = ncuts + 1;
	rg->fst_claimed = rg->fst_finished = false;
	rg->writers = writers;
	rg->stream = stream;
	rg->external_fst = fst && !stream;
	rg->stream_done = 0;
	MemSet(rg->range, 0, sizeof(rg->range));
	SpinLockRelease(&shared->mutex);
	ConditionVariableBroadcast(&rg->cv);
#ifdef SIFT_TESTING
	sift_test_range_pieces += rg->nranges;
#endif
}

static bool
fst_finished(SiftBuildShared *shared, int unused)
{
	bool		ok;

	SpinLockAcquire(&shared->mutex);
	ok = shared->ranges.fst_finished;
	SpinLockRelease(&shared->mutex);
	return ok;
}

static bool
range_taken(SiftBuildShared *shared, int i)
{
	bool		ok;

	SpinLockAcquire(&shared->mutex);
	ok = shared->ranges.next > i;
	SpinLockRelease(&shared->mutex);
	return ok;
}

/*
 * The ranges of the plan are appended to sw in order as they are done. The leader writes a range of its own only when nobody has taken the
 * one it appends next: while another participant has it, appending what is done overlaps with the encoding of the rest.
 */
void
sift_ranges_stitch(SiftBuildShared *shared, Relation index, SiftSegmentWriter *sw, SiftSegEntry *entry)
{
	SiftBuildRanges *rg = &shared->ranges;
	int			g = rg->gen;
	Size		budget = shared->budget;

	/* A segment merge keeps its destination writer live while making a range. Give each its own maintenance slice. */
	if (rg->nsegs > 0)
	{
		SiftSegReadPlan plan = {0};

		budget = budget >= 2 * SIFT_MEM_MIN_MAINT_BYTES ? budget - SIFT_MEM_MIN_MAINT_BYTES : 0;
		for (int i = 0; i < rg->nsegs; i++)
			sift_seg_read_plan_add(&plan, &rg->seg[i]);
		if (!sift_seg_read_plan_fits(&plan, budget))
			budget = 0;
	}
	else
		budget /= 2;
#ifdef SIFT_TESTING
	if (sift_test_fail_merge > 0 && sift_test_fail_who == 1)
		budget = shared->budget;
#endif

	if (rg->external_fst)
		sift_segw_external_fst(sw);
	for (int next = 0; next < rg->nranges;)
	{
		int			i;

		if (range_fin(shared, next))
		{
#ifdef SIFT_TESTING
			if (rg->nsegs > 0 && next == 0)
				SIFT_SPILL_GATE(SIFT_TEST_PHASE_BM25_MERGE_SPILL);
#endif
			stitch(shared, sw, g, next++);
		}
		else if (budget > 0 && budget >= rg->writer_mem && !range_taken(shared, next) && (i = take_range(shared, g)) >= 0)
			write_one(shared, index, g, i, budget);
		else
			wait_for(shared, range_fin, next);
	}
	if (rg->external_fst)
	{
		SiftSpool  *fst;

		wait_for(shared, fst_finished, 0);
		fst = sift_spool_open(sift_build_spool_arena(shared), &shared->fileset.fs, range_file(g, 0, 'f'), rg->fst);
		sift_segw_adopt_fst(sw, fst, rg->fst_estimate);
	}
	sift_segw_finish(sw, entry);
	if (rg->external_fst)
		sift_spool_delete(sift_build_spool_arena(shared), &shared->fileset.fs, range_file(g, 0, 'f'), rg->fst);
}

static SiftScoreRef
runs_score_ref(SiftScoreRef ref, SiftRun **runs, int nruns)
{
	uint64		docs = 0,
				dl = 0,
				fdl[SIFT_MAX_FIELDS] = {0};

	for (int i = 0; i < nruns; i++)
	{
		docs += runs[i]->ndocs;
		dl += runs[i]->sum_dl;
		for (int f = 0; f < runs[i]->nfields; f++)
			fdl[f] += runs[i]->sum_fdl[f];
	}
	ref.avgdl = (float4) ((double) dl / docs);
#ifdef SIFT_TESTING
	if (sift_test_segfmt > 0 && sift_test_segfmt < SIFT_SEGFMT_FIELDLIVE)
		return ref;
#endif
	for (int f = 0; f < SIFT_MAX_FIELDS; f++)
		ref.avgdl_ref[f] = (float4) ((double) fdl[f] / docs);
	return ref;
}

/* The workers that write ranges at once, each holding the run readers and a term's keys, raw positions and encoding buffers */
static int
admit_writers(BuildState *bs, SiftRun **runs, int nruns)
{
	int			workers = bs->pcxt->nworkers_launched;
	uint64		blob = 0;

	for (int i = 0; i < nruns; i++)
		blob += runs[i]->maxblob;
	bs->shared->ranges.writer_mem = sift_runs_reader_mem(nruns) + 4 * blob;
	return Min(workers, bs->shared->budget * (Size) workers / bs->shared->ranges.writer_mem);
}

/* False before writing when the runs cannot be split within the reader and encoder budget. */
bool
sift_ranges_write(BuildState *bs, SiftRun **runs, int nruns, bool spool, uint64 gen, SiftSegEntry *entry)
{
	sift_phase_visit(sift_resource_id(bm25_build_partition, ranges_write_visits, count));
	SiftBuildShared *shared = bs->shared;
	SiftBuildRanges *rg = &shared->ranges;
	SiftRunPlan plan = {.cuts = rg->cut};
	SiftSegmentWriter *sw;
	int			ncuts;
	int			writers;
	MemoryContext cxt;

	if (nruns > MAX_MERGE_FANIN || !sift_runs_splittable(runs, nruns))
		return false;
	if ((writers = admit_writers(bs, runs, nruns)) == 0)
		return false;
	/* the plan is read by the workers once it has a gen: nothing of the last group is still in use */
	ncuts = sift_runs_cuts(runs, nruns, TEST_KNOB(sift_test_range_bytes, RANGE_BYTES),
						   Min(MAX_RANGES, RANGES_PER_PARTICIPANT * (spool ? shared->nparticipants : writers)),
						   &plan, range_file(rg->gen + 1, 0, 's'));
	if (ncuts == 0)
		return false;
	for (int i = 0; i < nruns; i++)
	{
		rg->run[i].worker = runs[i]->worker;
		rg->run[i].id = runs[i]->id;
		rg->run[i].storage = runs[i]->storage;
	}
	rg->starts = plan.starts;
	rg->nruns = nruns;
	rg->nsegs = 0;
	rg->ref = runs_score_ref(bs->ref, runs, nruns);
	if (spool && !bs->attr_layout)
		sift_ranges_publish(shared, ncuts, writers, false);
	cxt = sift_mem_allocset_create(CurrentMemoryContext, "sift segment write");
	sw = sift_runs_write_docs(runs, nruns, shared->budget * (Size) shared->nparticipants,
							  bs->wt, gen, &bs->ref, cxt, progress_segment, bs);
	if (!spool)
	{
		ParallelContext *pcxt = bs->pcxt;
		RangeRecv  *recv;

		writers = Min(writers, ncuts + 1);
		recv = MemoryContextAllocZero(cxt, writers * sizeof(*recv));
		for (int w = 0; w < writers; w++)
		{
			shm_mq	   *mq = shm_mq_create(range_queue(shared, w), RANGE_QUEUE_BYTES);

			shm_mq_set_receiver(mq, MyProc);
			recv[w].mq = shm_mq_attach(mq, pcxt->seg, pcxt->worker[w].bgwhandle);
		}
		sift_segw_finish_docs(sw);
		sift_ranges_publish(shared, ncuts, writers, true);
		receive_ranges(shared, recv, sw);
		sift_runs_close(runs, nruns);
		sift_segw_finish(sw, entry);
	}
	else
	{
		if (bs->attr_layout)
		{
			sift_segw_finish_docs(sw);
			sift_ranges_publish(shared, ncuts, writers, false);
		}
		sift_ranges_stitch(shared, bs->index, sw, entry);
		sift_runs_close(runs, nruns);
	}
#ifdef SIFT_TESTING
	for (int i = 0; i < rg->nranges; i++)
		plan.reads += rg->range[i].start_bytes;
	ereport(DEBUG1, errmsg("sift run cuts: %d %d %d %d %llu %d %llu %llu %llu %llu %llu %zu",
						  rg->writers, nruns, plan.disk, ncuts, ULL(plan.samples), plan.live, ULL(plan.decodes),
						  ULL(plan.comparisons), ULL(plan.trailer), ULL(plan.reads + plan.copied),
						  ULL(plan.copied + rg->starts.len), plan.peak + sizeof(rg->cut) + sizeof(rg->starts)));
#endif
	sift_spool_delete(sift_build_spool_arena(shared), &shared->fileset.fs, range_file(rg->gen, 0, 's'), rg->starts);
	MemoryContextDelete(cxt);
	return true;
}
