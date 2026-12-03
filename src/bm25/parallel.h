/*
 * bm25/parallel.h - shared state of a parallel-aware Sift BM25 Search / Sift BM25 Count
 *
 *
 * The state lives in the custom scan node's DSM chunk. Range scans (heap-order
 * matches, count) hand out morsels of superblocks from one atomic counter.
 * A ranked scan hands out morsels of its bound-ordered units the same way and
 * shares the threshold: every participant keeps a top-k of what it scored,
 * publishes the k-th best score it holds (any participant's is a lower bound
 * of the final k-th best, so the maximum prunes for all), and the last one to
 * finish merges the published hits and emits them; the others return none.
 *
 * A filter the scan pushes down (the bitmap of the other quals) is built once, by the first participant that needs it, and published
 * in the area as the arrays of its masks, which every other participant reads in place.
 */
#ifndef SIFT_PARALLEL_H
#define SIFT_PARALLEL_H

#include "core/filter.h"
#include "core/par/topk.h"
#include "core/sift.h"

/* Streaming hit exchange buffer size (per spilling participant, ~12 KB in DSA) */
#define SIFT_PAR_STREAM_CHUNK	512

/* A ranked hit as exchanged between participants */
typedef struct SiftParHit
{
	SiftKey		key;			/* the visible tuple */
	SiftKey		root;			/* the index entry that found it (differs along a HOT chain) */
	float4		score;
} SiftParHit;

static inline int
sift_par_hit_cmp(const void *a, const void *b)
{
	const SiftParHit *x = a,
			   *y = b;

	if (x->score != y->score)
		return x->score > y->score ? -1 : 1;
	return x->key < y->key ? -1 : x->key > y->key;
}

typedef struct SiftParSlot
{
	dsa_pointer hits;
	int64		nhits;
	bool		streaming;		/* producer streams bounded chunks through hits */
	bool		ready;			/* streaming: chunk in hits is ready for the emitter */
	bool		eof;			/* streaming: producer finished */
} SiftParSlot;

/* The state of the pushed down filter: nobody has claimed it, a participant builds it, it is published */
#define SIFT_PAR_FILTER_NONE		0
#define SIFT_PAR_FILTER_BUILDING	1
#define SIFT_PAR_FILTER_READY		2

/* What the participants write at every morsel and every theta is in a cache line of its own, apart from the fields they only read and from the mutex (the SQLite host has no PG_CACHE_LINE_SIZE) */
#ifdef PG_CACHE_LINE_SIZE
#define SIFT_PAR_LINE	PG_CACHE_LINE_SIZE
#else
#define SIFT_PAR_LINE	128
#endif
#define SIFT_PAR_PAD(name, type)	char name[SIFT_PAR_LINE - sizeof(type)]

typedef struct SiftParShared
{
	int			nplanned;		/* participants the plan counts on: workers + leader */
	int			nslots;
	uint32		nsb;			/* range scans: superblocks [0, nsb) */
	uint32		morsel;			/* range scans: superblocks per claim */
	char		pad_plan[SIFT_PAR_LINE - 2 * sizeof(int) - 2 * sizeof(uint32)];
	pg_atomic_uint64 next;		/* next morsel */
	SIFT_PAR_PAD(pad_next, pg_atomic_uint64);
	SiftAtomicBound theta;		/* ranked: the threshold */
	SIFT_PAR_PAD(pad_theta, SiftAtomicBound);
	pg_atomic_uint32 filter_state;	/* SIFT_PAR_FILTER_* */
	ConditionVariable filter_cv;	/* signalled when the filter is ready */
	dsa_pointer filter_bm;		/* the published filter (SiftParFilterHdr, its superblocks, its rows) */
	char		pad_filter[SIFT_PAR_LINE];
	slock_t		mutex;			/* guards what follows */
	int			nattached;
	int			nfinished;
	bool		emitter_taken;
	bool		wbuf_taken;
	bool		stream_done;
	ConditionVariable stream_cv;
	pg_atomic_uint32 units_state;
	ConditionVariable units_cv;
	dsa_pointer units;
	int64		units_n;
	dsa_pointer bind;			/* ranked: bind of the leader, see sift_plan_export */
	Size		bind_len;
	SiftParSlot slot[FLEXIBLE_ARRAY_MEMBER];
} SiftParShared;

/* A participant's view */
typedef struct SiftPar
{
	SiftParShared *sh;
	dsa_area   *area;
	int			slot;
} SiftPar;

extern Size sift_par_estimate(int nworkers);

/* Leader: (re)initializes the chunk for a scan over nsb superblocks */
extern void sift_par_init(SiftParShared *sh, int nworkers, uint32 nsb);

extern void sift_par_reinit(SiftParShared *sh, dsa_area *area, int nworkers, uint32 nsb);

/* Leader: stores the bind payload (copied into the area) */
extern void sift_par_set_bind(SiftParShared *sh, dsa_area *area, const void *data, Size len);
extern const void *sift_par_get_bind(const SiftPar *par, Size *len);

/* A participant starts; slots are handed out in attach order */
extern void sift_par_attach(SiftPar *par);

/* Range scans: the next superblock range [lo, hi); the SiftNextRangeFn of the iterator */
extern bool sift_par_next_range(void *arg, uint32 *lo, uint32 *hi);

/* Ranked: single winner builds and sorts Unit[] directly in DSA; others attach to the shared pointer */
extern bool sift_par_units_claim(SiftPar *par);
extern void *sift_par_units_grow(SiftPar *par, int64 ncur, int64 ncap, Size width);
extern void sift_par_units_publish(SiftPar *par, int64 nunit);
extern void *sift_par_units_attach(SiftPar *par, int64 *nunit);

/* Ranked: the next morsel of units [lo, hi) of nunit; false when all are claimed */
extern bool sift_par_next_units(SiftPar *par, int64 nunit, int64 *lo, int64 *hi);

/* Format 2.1: per-segment/superblock-range parallel ranked dispatch (no serial Unit[] materialization) */
extern bool sift_par_next_task(SiftPar *par, int64 ntasks, int64 *task);

/* Ranked: units claimed so far, at most nunit */
extern int64 sift_par_units_claimed(const SiftPar *par, int64 nunit);

/* Ranked: true for the one participant that scores the write buffers' matches */
extern bool sift_par_claim_wbuf(SiftPar *par);

/* The pushed down filter: true for the one participant that must build it and publish it; the others attach to it */
extern bool sift_par_filter_claim(SiftPar *par);
extern void sift_par_filter_publish(SiftPar *par, const SiftFilter *filter);
/* Waits for the published filter; its masks stay in the area (the filter is read only) */
extern SiftFilter *sift_par_filter_attach(SiftPar *par, MemoryContext mcxt);

extern float4 sift_par_theta(const SiftPar *par);
extern void sift_par_raise_theta(SiftPar *par, float4 theta);

/* Ranked: publishes this participant's hits; then finish says whether it is the one to emit */
extern void sift_par_publish(SiftPar *par, const SiftParHit *hits, int64 n);
extern bool sift_par_finish(SiftPar *par);

/* The emitter: every published hit, palloc'd */
extern SiftParHit *sift_par_collect(SiftPar *par, int64 *n);

/* Streaming spilled hits between workers and emitter without reloading all ties into RAM/DSA */
typedef int (*SiftParNextFn) (void *arg, SiftParHit *buf, int max);
typedef bool (*SiftParEmitFn) (void *arg, const SiftParHit *hit);
extern bool sift_par_stream_finish(SiftPar *par, SiftParNextFn next, void *arg);
extern bool sift_par_needs_stream(const SiftPar *par, int64 max_hits);
extern void sift_par_merge_stream(SiftPar *par, SiftParNextFn self_next, void *self_arg,
								  SiftParEmitFn emit, void *emit_arg);

#endif							/* SIFT_PARALLEL_H */
