/*
 * test/unit/bm25/par_units_spill.c - single-winner shared DSA Unit[], streaming
 * spilled ties without reloading all ties into RAM/DSA, and wide-term (> 16)
 * cursor sort + monotonic conjunctive seeding in bm25/rank/stream.c.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include <pthread.h>
#include "test/common/check.h"
#include "test/common/pgshim.h"

static pthread_mutex_t alloc_mu = PTHREAD_MUTEX_INITIALIZER;
static Size max_ram_alloc;
static Size max_dsa_alloc;
static int	dsa_unit_allocs;
static int64 term_bound_find_calls;
static bool track_allocs;

static void *
track_palloc_extended(Size sz, int flags)
{
	pthread_mutex_lock(&alloc_mu);
	if (track_allocs && sz > max_ram_alloc)
		max_ram_alloc = sz;
	pthread_mutex_unlock(&alloc_mu);
	return calloc(1, Max(sz, 1));
}

static void
track_pfree(void *p)
{
	if (!track_allocs)
	{
		pfree(p);
		return;
	}
	free(p);
}

#define palloc(sz) (track_allocs ? track_palloc_extended((sz), 0) : palloc(sz))
#define palloc0(sz) (track_allocs ? track_palloc_extended((sz), 0) : palloc0(sz))
#define palloc_extended(sz, flags) (track_allocs ? track_palloc_extended((sz), (flags)) : palloc_extended((sz), (flags)))
#define pfree(p) track_pfree(p)

#include "bm25/parallel.c"
#include "bm25/bounds.c"
#include "bm25/rank/search.c"

static bool
wrap_leaf_bound_at(const SiftPlan *p, const RankSeg *rs, int leaf, uint32 gid, float4 *ub)
{
	term_bound_find_calls++;
	return leaf_bound_at(p, rs, leaf, gid, ub);
}

#define leaf_bound_at wrap_leaf_bound_at
#include "bm25/rank/stream.c"
#undef leaf_bound_at
#undef palloc
#undef palloc0
#undef palloc_extended
#undef pfree

int			work_mem = 64;

static pthread_mutex_t cv_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cv_cond = PTHREAD_COND_INITIALIZER;

Size
add_size(Size a, Size b)
{
	return a + b;
}

dsa_pointer
dsa_allocate_extended(dsa_area *a, size_t size, int flags)
{
	pthread_mutex_lock(&alloc_mu);
	if (track_allocs && size > max_dsa_alloc)
		max_dsa_alloc = size;
	if (!track_allocs)
		dsa_unit_allocs++;
	pthread_mutex_unlock(&alloc_mu);
	return (dsa_pointer) (uintptr_t) calloc(1, Max(size, 1));
}

void
dsa_free(dsa_area *a, dsa_pointer dp)
{
	free((void *) (uintptr_t) dp);
}

void *
dsa_get_address(dsa_area *a, dsa_pointer dp)
{
	return (void *) (uintptr_t) dp;
}

void
ConditionVariableInit(ConditionVariable *cv)
{
}

void
ConditionVariablePrepareToSleep(ConditionVariable *cv)
{
}

void
ConditionVariableSleep(ConditionVariable *cv, uint32 wait_event_info)
{
	struct timespec ts;

	clock_gettime(CLOCK_REALTIME, &ts);
	ts.tv_nsec += 1000000L;
	if (ts.tv_nsec >= 1000000000L)
	{
		ts.tv_sec++;
		ts.tv_nsec -= 1000000000L;
	}
	pthread_mutex_lock(&cv_mu);
	pthread_cond_timedwait(&cv_cond, &cv_mu, &ts);
	pthread_mutex_unlock(&cv_mu);
}

bool
ConditionVariableCancelSleep(void)
{
	return false;
}

void
ConditionVariableBroadcast(ConditionVariable *cv)
{
	pthread_mutex_lock(&cv_mu);
	pthread_cond_broadcast(&cv_cond);
	pthread_mutex_unlock(&cv_mu);
}

static void
stub_ub_accum(float4 *ub, const uint8 *bounds, float4 w, int n)
{
	for (int i = 0; i < n; i++)
		ub[i] += w * (float4) bounds[i];
}

static SiftKernels test_kern = {.ub_accum = stub_ub_accum};
const SiftKernels *sift_kern = &test_kern;

typedef struct MockTermBounds
{
	const SiftGroupBounds *gb;
	int			n;
} MockTermBounds;

const SiftGroupBounds *
sift_post_bounds(SiftPostingCursor *c, int *n)
{
	const MockTermBounds *m = (const MockTermBounds *) c;

	*n = m->n;
	return m->gb;
}

float4
sift_leaf_ub_weight(const SiftPlan *p, const EvalLeaf *l, int s, float4 w)
{
	return w;
}

void
sift_sr_release(SiftStreamReader *sr)
{
}

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return parent;
}

/* Mock SiftHitSpill backed by malloc (simulating disk-spilled sorted tuplesort) */
struct SiftHitSpill
{
	SiftParHit *arr;
	bool		ordered;
	int64		n;
	int64		cap;
	int64		pos;
};

SiftHitSpill *
sift_hitspill_begin(MemoryContext mcxt, int work_mem_kb, bool ordered)
{
	SiftHitSpill *s = calloc(1, sizeof(SiftHitSpill));

	s->ordered = ordered;
	return s;
}

void
sift_hitspill_put(SiftHitSpill *s, SiftKey key, SiftKey root, float4 score)
{
	if (s->n == s->cap)
	{
		s->cap = Max(256, s->cap * 2);
		s->arr = realloc(s->arr, (size_t) s->cap * sizeof(SiftParHit));
	}
	s->arr[s->n++] = (SiftParHit) {key, root, score};
}

static int sorts;

void
sift_hitspill_finish(SiftHitSpill *s)
{
	if (s->ordered)
		return;
	sorts++;
	if (s->n > 1)
		qsort(s->arr, (size_t) s->n, sizeof(SiftParHit), sift_par_hit_cmp);
	s->pos = 0;
}

bool
sift_hitspill_next_pair(SiftHitSpill *s, SiftKey *key, SiftKey *root, float4 *score)
{
	if (s->pos >= s->n)
		return false;
	if (key)
		*key = s->arr[s->pos].key;
	if (root)
		*root = s->arr[s->pos].root;
	*score = s->arr[s->pos].score;
	s->pos++;
	return true;
}

bool
sift_hitspill_next(SiftHitSpill *s, SiftKey *key, float4 *score)
{
	return sift_hitspill_next_pair(s, NULL, key, score);
}

void
sift_hitspill_end(SiftHitSpill *s)
{
	free(s->arr);
	free(s);
}

/* T3-14a: single winner builds/sorts Unit[] directly in DSA; other worker reads shared DSA pointer */
static void
check_shared_dsa_units(void)
{
	const int	nsb = 200;
	SiftGroupBounds *gb = palloc0((Size) nsb * sizeof(SiftGroupBounds));
	MockTermBounds mock = {gb, nsb};
	SiftPostingCursor *pcs[1] = {(SiftPostingCursor *) &mock};
	SiftPostingCursor **leafpc[1] = {pcs};
	LeafTerm	lterm = {.w = 1.0f};
	LeafTerm   *lterms_ptr[1] = {&lterm};
	int			nterms[1] = {1};
	EvalLeaf	leaf = {.scoring = true, .nterms = nterms, .terms = lterms_ptr};
	EvalNode	root = {.kind = EN_LEAF, .leaf = 0};
	SiftSegment seg_dummy = {0};
	SiftSegment *segs[1] = {&seg_dummy};
	SiftPlan	plan0 = {.mcxt = CurrentMemoryContext, .nsegs = 1, .seg = segs, .nleaves = 1, .leaves = &leaf, .root = &root};
	SiftPlan	plan1 = plan0;
	RankSeg		rs0 = {.s = 0, .root = (sift_cur *) 1, .cs = {.leafpc = leafpc}};
	RankSeg		rs1 = rs0;
	SiftRanker	r0 = {.plan = &plan0, .seg = &rs0, .k = 10};
	SiftRanker	r1 = {.plan = &plan1, .seg = &rs1, .k = 10};
	SiftParShared *sh = calloc(1, sift_par_estimate(2));
	SiftPar		par0 = {sh, NULL, 0};
	SiftPar		par1 = {sh, NULL, 0};

	for (int j = 0; j < nsb; j++)
	{
		gb[j].gid = (uint32) j;
		gb[j].bound = (uint8) (1 + (j * 37) % 200);
		memset(gb[j].blk_bound, gb[j].bound, SIFT_BLKS_PER_SB);
	}
	sift_par_init(sh, 2, nsb);
	dsa_unit_allocs = 0;
	sift_rank_parallel(&r0, &par0);
	SIFT_CHECKF(r0.nunit == nsb && r0.unit != NULL, "winner built %lld units", (long long) r0.nunit);
	for (int i = 1; i < nsb; i++)
		SIFT_CHECKF(r0.unit[i - 1].maxub >= r0.unit[i].maxub, "shared units not sorted descending at %d", i);
	sift_rank_parallel(&r1, &par1);
	SIFT_CHECKF(r1.nunit == nsb && r1.unit == r0.unit,
				"other worker did not share DSA Unit[] pointer (r0=%p, r1=%p)", (void *) r0.unit, (void *) r1.unit);
	SIFT_CHECKF(r0.unit == dsa_get_address(NULL, sh->units),
				"winner Unit[] is not the shared DSA pointer");
	sift_par_reinit(sh, NULL, 2, 0);
	free(sh);
	pgshim_reset();
}

/* T3-14b: parallel workers with spilled ties stream without reloading all ties into RAM/DSA */
#define SPILL_TIES_PER_WORKER	8192

typedef struct WorkerArg
{
	SiftPar		par;
	SiftPlan	plan;
	SiftRanker	r;
	int			id;
} WorkerArg;

static void *
merge_worker(void *arg)
{
	WorkerArg  *wa = arg;

	rank_merge_shared(&wa->r);
	return NULL;
}

static void
check_streaming_spilled_ties(void)
{
	SiftParShared *sh = calloc(1, sift_par_estimate(1));
	WorkerArg	w[2];
	pthread_t	th;
	int			emitter = -1;
	int64		got = 0;
	SiftKey		prev_key = 0;
	SiftKey		key,
				root;
	float4		score;

	memset(w, 0, sizeof(w));
	sift_par_init(sh, 1, 0);
	work_mem = 64;				/* rank_fits = 32 KB = 2048 SiftHits */
	for (int p = 0; p < 2; p++)
	{
		w[p].id = p;
		w[p].par = (SiftPar) {sh, NULL, 0};
		sift_par_attach(&w[p].par);
		w[p].plan.mcxt = CurrentMemoryContext;
		w[p].r.plan = &w[p].plan;
		w[p].r.par = &w[p].par;
		w[p].r.K = 10;
		w[p].r.ties = true;
		w[p].r.spill_ok = true;
		w[p].r.spill = sift_hitspill_begin(CurrentMemoryContext, work_mem / 2, false);
		for (int i = 0; i < SPILL_TIES_PER_WORKER; i++)
		{
			SiftKey		k = (SiftKey) (i * 2 + p + 1);

			sift_hitspill_put(w[p].r.spill, k, k, 5.0f);
		}
		sift_hitspill_finish(w[p].r.spill);
		w[p].r.nhit = SPILL_TIES_PER_WORKER;
	}

	max_ram_alloc = 0;
	max_dsa_alloc = 0;
	track_allocs = true;
	pthread_create(&th, NULL, merge_worker, &w[0]);
	rank_merge_shared(&w[1].r);
	pthread_join(th, NULL);
	SIFT_CHECK(sorts == 2);
	track_allocs = false;

	for (int p = 0; p < 2; p++)
		if (w[p].r.nhit > 0)
			emitter = p;
	SIFT_CHECKF(emitter >= 0, "no emitter selected");
	SIFT_CHECKF(w[emitter].r.nhit == 2 * SPILL_TIES_PER_WORKER,
				"emitter nhit %lld != %d", (long long) w[emitter].r.nhit, 2 * SPILL_TIES_PER_WORKER);
	SIFT_CHECKF(w[emitter].r.spill != NULL, "emitter did not keep merged spilled ties in spill");
	/* Must stream in bounded chunks, never allocating full SPILL_TIES_PER_WORKER * sizeof(SiftParHit) = 196 KB */
	SIFT_CHECKF(max_ram_alloc <= 64 * 1024,
				"spilled tie merge reloaded %zu bytes into RAM (limit 65536)", (size_t) max_ram_alloc);
	SIFT_CHECKF(max_dsa_alloc <= 64 * 1024,
				"spilled tie merge reloaded %zu bytes into DSA (limit 65536)", (size_t) max_dsa_alloc);
	while (sift_hitspill_next_pair(w[emitter].r.spill, &key, &root, &score))
	{
		SIFT_CHECKF(score == 5.0f && key > prev_key, "merged order broken at %lld (key %llu <= %llu)",
					(long long) got, (unsigned long long) key, (unsigned long long) prev_key);
		prev_key = key;
		got++;
	}
	SIFT_CHECKF(got == 2 * SPILL_TIES_PER_WORKER, "merged tie count %lld != %d",
				(long long) got, 2 * SPILL_TIES_PER_WORKER);
	rank_spill_end(&w[emitter].r);
	sift_par_reinit(sh, NULL, 1, 0);
	free(sh);
}

/* T3-15: > 16 scoring leaves use qsort, and conjunctive seeding uses monotonic advance / sampling */
static void
check_stream_wide_conjunctive(void)
{
	const int	nleaves = 24;
	const int	nsb = 2000;
	EvalLeaf   *leaves = palloc0(nleaves * sizeof(EvalLeaf));
	EvalNode   *kids = palloc0(nleaves * sizeof(EvalNode));
	EvalNode  **kidp = palloc0(nleaves * sizeof(EvalNode *));
	EvalNode	root = {.kind = EN_AND, .nchild = nleaves, .child = kidp};
	int		   *nterms = palloc0(nleaves * sizeof(int));
	SiftGroupBounds *gb = palloc0((Size) nsb * sizeof(SiftGroupBounds));
	RkTerm	   *terms = palloc0(nleaves * sizeof(RkTerm));
	float4	   *lmax = palloc0(nleaves * sizeof(float4));
	int		   *first = palloc0(nleaves * sizeof(int));
	SiftSegment *segs[1] = {NULL};
	SiftPlan	plan = {.mcxt = CurrentMemoryContext, .nsegs = 1, .seg = segs, .nleaves = nleaves, .leaves = leaves, .root = &root};
	RankSeg		rs = {.s = 0, .root = (sift_cur *) 1, .lmax = lmax, .term = terms, .nterm = nleaves, .first = first};
	SiftRanker	r = {.plan = &plan, .seg = &rs, .k = 10, .mode = SIFT_RM_CONJUNCTIVE};
	Unit		seed[RANK_SEED];
	int			nseed;
	UnitStream *st;

	for (int g = 0; g < nsb; g++)
	{
		gb[g].gid = (uint32) g;
		gb[g].bound = (uint8) (1 + (g * 17) % 200);
		memset(gb[g].blk_bound, gb[g].bound, SIFT_BLKS_PER_SB);
	}
	for (int i = 0; i < nleaves; i++)
	{
		nterms[i] = 1;
		leaves[i].scoring = true;
		leaves[i].nterms = &nterms[i];
		kids[i] = (EvalNode) {.kind = EN_LEAF, .leaf = i};
		kidp[i] = &kids[i];
		first[i] = i;
		lmax[i] = (float4) (nleaves - i);	/* descending so sort must reorder all 24 */
		terms[i] = (RkTerm) {.gb = gb, .ngb = nsb, .ubw = 0.01f * (float4) (nleaves - i), .tub = lmax[i]};
	}

	term_bound_find_calls = 0;
	nseed = rank_seed_units(&r, seed);
	SIFT_CHECKF(nseed > 0 && nseed <= RANK_SEED, "conjunctive seed count %d out of range", nseed);
	for (int i = 1; i < nseed; i++)
		SIFT_CHECKF(seed[i - 1].gid < seed[i].gid, "seeds not strictly ascending at %d", i);
	/* Old per-SB unit_at() did nsb * nleaves = 48,000 term_bound_find calls; monotonic advance does <= RANK_SEED * nleaves */
	SIFT_CHECKF(term_bound_find_calls <= (int64) RANK_SEED * nleaves,
				"conjunctive seeding did %lld term_bound_find calls (expected <= %d)",
				(long long) term_bound_find_calls, RANK_SEED * nleaves);

	st = seg_stream(&r, 0);
	SIFT_CHECKF(st->ncur == nleaves, "stream ncur %d != %d", st->ncur, nleaves);
	for (int i = 1; i < st->ncur; i++)
		SIFT_CHECKF(st->cur[i - 1].lmax <= st->cur[i].lmax, "stream cursors not sorted ascending at %d", i);
	pgshim_reset();
}

int
main(void)
{
	check_shared_dsa_units();
	check_streaming_spilled_ties();
	check_stream_wide_conjunctive();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
sift_cur *phrase_cursor(SiftPlan *p, int s, int ph, sift_cur *kid, const IterCurs *ic, MemoryContext cx) { pgshim_unreached("phrase_cursor"); }
void sift_codec_corrupt(const char *what) { pgshim_unreached("sift_codec_corrupt"); }
bool sift_plan_tail_settled(const SiftPlan *plan, float4 theta) { pgshim_unreached("sift_plan_tail_settled"); }
void sift_plan_widen(SiftPlan *plan, float4 theta) { pgshim_unreached("sift_plan_widen"); }
bool sift_post_blob_cached(const SiftStreamReader *sr, const SiftTermInfo *info) { pgshim_unreached("sift_post_blob_cached"); }
bool sift_post_blob_range(const SiftTermInfo *info, uint64 *off, uint64 *len) { pgshim_unreached("sift_post_blob_range"); }
sift_cur * sift_post_cursor(SiftPostingCursor *c) { pgshim_unreached("sift_post_cursor"); }
uint8 sift_post_max_bound(const SiftPostingCursor *c) { pgshim_unreached("sift_post_max_bound"); }
SiftPostingCursor * sift_post_open(SiftStreamReader *sr, const SiftTermInfo *info, MemoryContext mcxt) { pgshim_unreached("sift_post_open"); }
SiftPostingCursor * sift_post_open_blob(const SiftTermInfo *info, const uint8 *blob, MemoryContext mcxt) { pgshim_unreached("sift_post_open_blob"); }
const SiftGroupBounds * sift_post_window_bound(SiftPostingCursor *c, uint32 i) { pgshim_unreached("sift_post_window_bound"); }
uint32 sift_post_window_count(const SiftPostingCursor *c) { pgshim_unreached("sift_post_window_count"); }
int sift_post_window_max_bound(const SiftPostingCursor *c, uint32 win) { pgshim_unreached("sift_post_window_max_bound"); }
uint32 sift_post_window_seek(SiftPostingCursor *c, uint32 start, uint32 gid) { pgshim_unreached("sift_post_window_seek"); }
sift_cur * sift_seg_live_cursor(SiftSegment *seg, MemoryContext cx) { pgshim_unreached("sift_seg_live_cursor"); }
bool sift_seg_apply_live_bounds(SiftSegment *seg, uint64 post_off, uint32 sb, const uint8 disk[SIFT_BLKS_PER_SB], uint8 out[SIFT_BLKS_PER_SB]) { pgshim_unreached("sift_seg_apply_live_bounds"); }
uint64 sift_sr_prefetch_multi(const SiftMultiRange *ranges, int n) { pgshim_unreached("sift_sr_prefetch_multi"); }
