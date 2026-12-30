/*
 * bridge.c - temporary: it goes when the plugin uses the Rust engine of sift-bm25 for reading and writing. See bridge.h.
 */
#include "bridge.h"

#include <pthread.h>
#include <unistd.h>

#include "bm25/query/query.h"
#include "bm25/runs.h"
#include "core/cpu.h"
#include "core/span.h"

static pthread_once_t init_once = PTHREAD_ONCE_INIT;

static void
codec_rebind(const SiftCpu *cpu)
{
	static const int isa[] = {SIFT_ISA_SCALAR, SIFT_ISA_AVX2, SIFT_ISA_AVX512};

	for (int level = cpu->active; !sift_set_isa(isa[level]); level--)
		;
}

static void
rust_rebind(const SiftCpu *cpu)
{
	SiftRsCpu	rs_cpu = {cpu->flags, (uint32_t) cpu->detected, (uint32_t) cpu->active};

	sift_rs_cpu_rebind(&rs_cpu);
}

static void
engine_init(void)
{
	SiftRsCpu	rs_cpu;
	SiftErrBuf	eb = {0};
	int			level;

	sq_mem_init();
	sift_cpu_init();
	rs_cpu = (SiftRsCpu) {sift_cpu.flags, (uint32_t) sift_cpu.detected, (uint32_t) sift_cpu.active};
	if (sift_rs_abi_version() != SIFT_RS_ABI_VERSION || sift_rs_init(&rs_cpu, &eb) != SIFT_STATUS_OK)
		abort();
	sift_init();
	sift_cpu_register(rust_rebind);
	sift_cpu_register(codec_rebind);
	sift_kernels_init();
	if ((level = sift_cpu_parse_level(getenv("SIFT_SIMD"))) >= 0)
		sift_cpu_set_level(level);
}

/* The directory of the temporary files: called once, before anything else */
void
br_temp_dir(const char *dir)
{
	sq_tmpdir = strdup(dir);
}

static void
enter_thread(void)
{
	pthread_once(&init_once, engine_init);
	sq_mem_init();
}

static MemoryContext
enter(void)
{
	enter_thread();
	return AllocSetContextCreate(TopMemoryContext, "sift operation", ALLOCSET_DEFAULT_SIZES);
}

/* Runs body in the memory context cx: 0, or -1 with the message in err */
#define TRY_IN(cx, err, body) \
	({ int rc_ = 0; \
	   MemoryContext old_ = MemoryContextSwitchTo(cx); \
	   SQ_TRY(); body; SQ_CATCH(); snprintf(err, BR_ERR, "%s", sq_errmsg()); rc_ = -1; SQ_END(); \
	   MemoryContextSwitchTo(old_); \
	   rc_; })

/* TRY_IN with a context of its own */
#define RUN(err, body) \
	({ MemoryContext cx_ = enter(); \
	   int res_ = TRY_IN(cx_, err, body); \
	   MemoryContextDelete(cx_); \
	   res_; })

/* The callback has kept its own message */
#define CALLBACK(result) \
	({ __typeof__(result) r_ = (result); \
	   if (r_ < 0) \
		   elog(ERROR, "sift: stopped"); \
	   r_; })

/* ------------------------------------------------ indexes and files */

size_t
lower_bound(const int64 *a, size_t n, int64 v)
{
	size_t		lo = 0,
				hi = n;

	SIFT_BISECT(size_t, mid, lo, hi, a[mid] < v);
	return lo;
}

static int
put_string(SiftRel *sr, size_t *at, const char *s)
{
	size_t		len = strlen(s) + 1,
				start = *at;

	if (len == 1)
		return 0;
	if (start + len > sizeof(sr->optstr))
		elog(ERROR, "sift: stemmer and fields do not fit the options");
	memcpy(sr->optstr + start, s, len);
	*at += len;
	return (int) (offsetof(SiftRel, optstr) - offsetof(SiftRel, opts) + start);
}

static void
set_options(SiftRel *sr, const BrOptions *o, bool check)
{
	SiftAnalyzerConfig cfg;
	size_t		at = 0;

	sr->opts.k1 = o->k1;
	sr->opts.b = o->b;
	sr->opts.case_folding = o->case_folding;
	sr->opts.accent_folding = o->accent_folding;
	sr->opts.positions = o->positions;
	sr->opts.prefix_index = o->prefix_index;
	sr->opts.analyzer = o->keyword ? SIFT_ANALYZER_KEYWORD : SIFT_ANALYZER_TEXT;
	sr->opts.stemmer = put_string(sr, &at, o->stemmer);
	sr->opts.fields = put_string(sr, &at, o->fields);
	if (!check)
		return;
	sift_analyzer_config_from_options(&sr->opts, &cfg);
	if (cfg.stemmer == SIFT_STEM_TS)
		sift_ts_open(cfg.tsconfig, CurrentMemoryContext);
}

SiftRel *
br_open(const char *name, const char *dir, uint32 dpp, const BrOptions *o, bool check, char *err)
{
	SiftRel    *sr;

	sift_rel_create(name, dir, dpp, &sr);
	if (RUN(err, set_options(sr, o, check)) == 0)
		return sr;
	sift_rel_view_free(&sr->rel);
	return NULL;
}

void
br_close(SiftRel *sr)
{
	sift_rel_destroy(&sr->rel);
}

int
br_map(const char *path, BrSegment *s, char *err)
{
	return RUN(err, s->map = sift_map_path(path, s->slot, &s->blocks));
}

void
br_unmap(const BrSegment *s)
{
	sift_unmap(s->map, s->blocks);
}

/* A handle of its own on the index, with these segments: the engine may change it */
static SiftRel *
view(const SiftRel *sr, const BrSegment *segs, size_t n)
{
	SiftRel    *v;

	sift_rel_view(sr, &v);
	for (size_t i = 0; i < n; i++)
		sift_slot_attach(v, segs[i].slot, segs[i].map, segs[i].blocks);
	return v;
}

static SiftScoreRef
score_ref(const SiftRel *sr)
{
	return (SiftScoreRef) {sr->opts.k1, sr->opts.b, 0};
}

/* ------------------------------------------------ building */

struct BrBuild
{
	const SiftRel *sr;
	MemoryContext cx;
	SiftAnalyzer *an;
	SiftInvBuf *inv;
	SiftRun   **runs;
	int			nruns,
				maxruns;
};

static void
build_init(BrBuild *b, size_t budget)
{
	SiftAnalyzerConfig cfg;

	sift_analyzer_config_from_options(&b->sr->opts, &cfg);
	b->an = sift_analyzer_create(&cfg, b->cx);
	sift_analyzer_set_positions(b->an, b->sr->opts.positions);
	b->inv = sift_inv_create(budget, b->cx, b->sr->opts.positions);
	b->maxruns = 16;
	b->runs = palloc(b->maxruns * sizeof(SiftRun *));
}

BrBuild *
br_build(const SiftRel *sr, size_t budget, char *err)
{
	BrBuild    *b = calloc(1, sizeof(BrBuild));

	if (b == NULL)
	{
		snprintf(err, BR_ERR, "sift: out of memory");
		return NULL;
	}
	b->sr = sr;
	b->cx = enter();
	if (TRY_IN(b->cx, err, build_init(b, budget)) == 0)
		return b;
	br_build_free(b);
	return NULL;
}

void
br_build_free(BrBuild *b)
{
	enter_thread();
	MemoryContextDelete(b->cx);
	free(b);
}

static void
build_spill(BrBuild *b)
{
	if (b->nruns == b->maxruns)
		b->runs = repalloc(b->runs, (b->maxruns *= 2) * sizeof(SiftRun *));
	b->runs[b->nruns++] = sift_inv_spill(b->inv);
}

static void
build_add(BrBuild *b, int64 doc, const char *text, size_t len)
{
	SiftTermFreq *terms;
	uint32		dl;
	ItemPointerData tid;
	int			n;

	sift_key_to_tid(sift_docid_key(b->sr, doc), &tid);
	n = sift_analyze_doc(b->an, text, len, &terms, &dl);
	sift_inv_add(b->inv, &tid, terms, n, dl);
	sift_analyzer_reset(b->an);
	if (sift_inv_full(b->inv))
		build_spill(b);
}

int
br_build_add(BrBuild *b, int64 doc, const char *text, size_t len, char *err)
{
	enter_thread();
	return TRY_IN(b->cx, err, build_add(b, doc, text, len));
}

/* Runs or the buffer into the segment s; the caller names or closes the file */
static void
write_segment(const SiftRel *sr, SiftInvBuf *inv, SiftRun **runs, int nruns, uint64 gen, bool mem, BrSegment *s, SiftWriteTarget **wt)
{
	SiftScoreRef ref = score_ref(sr);

	*wt = sift_wt_begin_at(sr, s->slot, mem);
	if (nruns == 0)
		sift_inv_write(inv, *wt, gen, &ref, &s->e);
	else
		sift_runs_write(runs, nruns, *wt, gen, &ref, &s->e);
	sift_wt_finish(*wt);
	if (mem)
	{
		s->map = sift_map_fd(sift_wt_fd(*wt), s->slot, &s->blocks);
		close(sift_wt_fd(*wt));
	}
	*wt = NULL;
}

static void
build_end(BrBuild *b, uint64 gen, bool mem, BrSegment *s, SiftWriteTarget **wt)
{
	if (b->nruns > 0 && !sift_inv_empty(b->inv))
		build_spill(b);
	write_segment(b->sr, b->inv, b->runs, b->nruns, gen, mem, s, wt);
}

int
br_build_end(BrBuild *b, uint64 gen, bool mem, BrSegment *s, char *err)
{
	SiftWriteTarget *wt = NULL;
	int			rc;

	enter_thread();
	rc = TRY_IN(b->cx, err, build_end(b, gen, mem, s, &wt));
	if (wt)
		sift_wt_abort(wt);
	return rc;
}

/* ------------------------------------------------ merging */

/* Deletes from the segment the dead documents it still holds and notes them */
static void
drop_dead(const SiftRel *sr, SiftSegment *seg, const SiftSegEntry *e, BrMerge *m)
{
	int64		end = (int64) (e->sb_hi + 1) * SIFT_SB_PAGES * sr->dpp;

	for (size_t i = lower_bound(m->dead, m->ndead, (int64) e->sb_lo * SIFT_SB_PAGES * sr->dpp); i < m->ndead && m->dead[i] < end; i++)
		if (sift_seg_delete_key(seg, sift_docid_key(sr, m->dead[i])))
		{
			if (m->ndropped == m->ndead)
				elog(ERROR, "sift: a document is in two segments");
			m->dropped[m->ndropped++] = m->dead[i];
		}
}

/* The sources are mapped anew: the deletes go to private copies of their pages, which no query sees */
static void
merge(SiftRel *own, BrMerge *m, SiftWriteTarget **wt)
{
	SiftRun   **runs = palloc(m->n * sizeof(SiftRun *));
	SiftScoreRef ref = score_ref(own);
	int			nruns = 0;

	for (size_t i = 0; i < m->n; i++)
	{
		const BrSegment *src = &m->src[i];
		char		path[600];
		SiftSegment *seg;

		snprintf(path, sizeof(path), "%s/seg-%llu.sift", own->dir, (unsigned long long) src->e.gen);
		sift_slot_map(own, src->slot, path);
		seg = sift_seg_open(&own->rel, &src->e, CurrentMemoryContext);
		drop_dead(own, seg, &src->e, m);
		if ((runs[nruns] = sift_run_from_segment(seg, &ref, CurrentMemoryContext)) != NULL)
			nruns++;
		sift_seg_close(seg);
	}
	if (nruns > 0)
		write_segment(own, NULL, runs, nruns, m->gen, false, &m->s, wt);
}

int
br_merge(const SiftRel *sr, BrMerge *m, char *err)
{
	SiftRel    *own;
	SiftWriteTarget *wt = NULL;
	int			rc;

	sift_rel_create(sr->rel.relname, sr->dir, sr->dpp, &own);
	own->opts = sr->opts;
	memcpy(own->optstr, sr->optstr, sizeof(own->optstr));
	rc = RUN(err, merge(own, m, &wt));
	if (wt)
		sift_wt_abort(wt);
	sift_rel_destroy(&own->rel);
	return rc;
}

static void
holds(SiftRel *v, const BrSegment *s, const int64 *docs, size_t n, size_t *held)
{
	SiftSegment *seg = sift_seg_open(&v->rel, &s->e, CurrentMemoryContext);

	for (size_t i = 0; i < n; i++)
		*held += sift_seg_live_rank(seg, sift_docid_key(v, docs[i])) >= 0;
	sift_seg_close(seg);
}

int
br_holds(const SiftRel *sr, const BrSegment *s, const int64 *docs, size_t n, size_t *held, char *err)
{
	SiftRel    *v = view(sr, s, 1);
	int			rc;

	*held = 0;
	rc = RUN(err, holds(v, s, docs, n, held));
	sift_rel_view_free(&v->rel);
	return rc;
}

/* ------------------------------------------------ searching */

typedef struct Search
{
	const BrQuery *q;
	SiftRel    *v;
	SiftDirSnapshot *snap;
	SiftPlan   *plan;
	int			(*take) (void *ctx, const int64 *docs, size_t n);
} Search;

static bool
counts(const BrQuery *q, int64 doc)
{
	for (int i = 0; i < 2; i++)
		if (bsearch(&doc, q->dead[i], q->ndead[i], sizeof(int64), sift_cmp_i64))
			return false;
	return q->only == NULL || bsearch(&doc, q->only, q->nonly, sizeof(int64), sift_cmp_i64);
}

static bool
verify(void *arg, ItemPointer tid, bool want_doc, text **doc)
{
	Search	   *s = arg;
	int64		id = sift_key_docid(s->v, sift_key_from_tid(tid));
	const char *t;
	size_t		len;

	if (!counts(s->q, id))
		return false;
	if (!want_doc)
		return true;
	if (CALLBACK(s->q->recheck(s->q->ctx, id, &t, &len)) == 0)
		return false;
	*doc = palloc(VARHDRSZ + len);
	SET_VARSIZE(*doc, VARHDRSZ + len);
	memcpy(VARDATA_ANY(*doc), t, len);
	return true;
}

static void
search_init(Search *s, int flags)
{
	const BrQuery *q = s->q;
	SiftIndexState *st;
	SiftQuery **query = palloc(sizeof(SiftQuery *));	/* the plan keeps the array */
	SiftAnalyzerConfig cfg;

	sift_analyzer_config_from_options(&s->v->opts, &cfg);
	s->snap->meta.analyzer_hash = cfg.hash;
	s->snap->meta.k1 = s->v->opts.k1;
	s->snap->meta.b = s->v->opts.b;
	s->snap->nsegs = q->nsegs;
	for (size_t i = 0; i < q->nsegs; i++)
		s->snap->segs[i] = q->segs[i].e;
	for (int i = 0; i < 2; i++)
	{
		s->v->dead[i] = q->dead[i];
		s->v->ndead[i] = q->ndead[i];
	}
	st = sift_state_open_dir(&s->v->rel, CurrentMemoryContext, s->snap);
	*query = sift_state_query(st, q->text, q->len);
	s->plan = sift_plan_bind(st, query, 1, flags);
	if (q->only)
		sift_plan_set_filter(s->plan, sift_filter_from_docids(s->v, q->only, q->nonly, CurrentMemoryContext));
}

/* RUN with a search s over q */
#define SEARCH(sr, q_, flags, err, body) \
	({ Search	s = {.q = (q_),.v = view(sr, (q_)->segs, (q_)->nsegs),.snap = sift_dir_alloc((q_)->nsegs)}; \
	   int		found_ = RUN(err, (search_init(&s, flags), body)); \
	   sift_rel_view_free(&s.v->rel); \
	   free(s.snap); \
	   found_; })

int
br_count(const SiftRel *sr, const BrQuery *q, int64 *count, char *err)
{
	return SEARCH(sr, q, 0, err, *count = sift_eval_count(s.plan, &(SiftVis) {.heap = &s.v->rel}, verify, &s));
}

static void
take_page(void *arg, BlockNumber blk, const uint64 *offmask)
{
	Search	   *s = arg;
	int64		docs[SIFT_OFFMASK_WORDS * 64];
	size_t		n = 0;

	for (int w = 0; w < SIFT_OFFMASK_WORDS; w++)
		for (uint64 m = offmask[w]; m; m &= m - 1)
			docs[n++] = (int64) blk * s->v->dpp + w * 64 + __builtin_ctzll(m);
	CALLBACK(s->take(s->q->ctx, docs, n));
}

int
br_matches(const SiftRel *sr, const BrQuery *q, int (*take) (void *ctx, const int64 *docs, size_t n), char *err)
{
	return SEARCH(sr, q, 0, err, (s.take = take, sift_eval_pages(s.plan, &(SiftVis) {.heap = &s.v->rel}, verify, &s, take_page, &s)));
}

static void
rank(Search *s, size_t k, int64 (*take) (void *ctx, const int64 *docs, const float *scores, size_t n))
{
	SiftRanker *r = sift_rank_begin(s->plan, k, verify, s);
	int64	   *docs = palloc(k * sizeof(int64));
	float	   *scores = palloc(k * sizeof(float));
	ItemPointerData tid;

	while (k > 0)
	{
		size_t		got = 0;
		int64		kept;

		while (got < k && sift_rank_next(r, &tid, &scores[got]))
			docs[got++] = sift_key_docid(s->v, sift_key_from_tid(&tid));
		kept = CALLBACK(take(s->q->ctx, docs, scores, got));
		if (got < k)
			break;
		k -= kept;
	}
	sift_rank_end(r);
}

int
br_rank(const SiftRel *sr, const BrQuery *q, size_t k, int64 (*take) (void *ctx, const int64 *docs, const float *scores, size_t n), char *err)
{
	return SEARCH(sr, q, SIFT_BIND_SCORE, err, rank(&s, k, take));
}

static void
tokens(const SiftRel *sr, const char *text, size_t len, void *ctx, int (*take) (void *ctx, const char *word, size_t len))
{
	SiftAnalyzerConfig cfg;
	SiftToken  *toks;
	int			n;

	sift_analyzer_config_from_options(&sr->opts, &cfg);
	n = sift_analyze_tokens(sift_analyzer_create(&cfg, CurrentMemoryContext), text, len, &toks);
	for (int i = 0; i < n; i++)
		CALLBACK(take(ctx, toks[i].str, toks[i].len));
}

int
br_tokens(const SiftRel *sr, const char *text, size_t len, void *ctx, int (*take) (void *ctx, const char *word, size_t len), char *err)
{
	return RUN(err, tokens(sr, text, len, ctx, take));
}
