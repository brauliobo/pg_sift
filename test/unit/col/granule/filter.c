/*
 * col/granule/filter.c - the filters of a granule on pool threads (col/granule/filter_a.c): four workers filter every granule of the fixture by equality, IN, range, prefix, LIKE '%lit%', NOT
 * LIKE and the NULL tests, in an arena of their own that they rewind between granules, on zstd, LZ4, dictionary, FSST, view and integer chunks, at every SIMD level the CPU runs. The masks are
 * those of the backend path on the setup thread (and of a bytewise test of the decoded values), the strings the filter keeps are those of the decode, a damaged chunk is an error as data, and an
 * arena that is full is SIFT_ERR_ARENA_FULL, with the palloc/ereport trap of trapshim.h armed on every worker.
 */
#include "postgres.h"

#include "lib/stringinfo.h"

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/granule/cfilt/cc.h"
#include "col/granule/cfilt/str_simd.h"
#include "col/granule/filter.h"
#include "col/granule/int.h"
#include "core/par/arena.h"
#include "core/cpu.h"
#include "core/testrng.h"
#include "fixture.h"
#include "test/common/pgshim.h"
#include "test/common/check.h"

#define WORKERS		4
#define GRANULES	10
#define ARENA_BYTES	(2 * 1024 * 1024)
#define SET_KEYS	12
#define ENC_BIT(e)	(UINT64CONST(1) << (e))
#define ENCS_REQUIRED (ENC_BIT(SIFT_CENC_INT_FOR) | ENC_BIT(SIFT_CENC_INT_DELTA) | ENC_BIT(SIFT_CENC_INT_CONST) | ENC_BIT(SIFT_CENC_DICT_CODE) | \
					   ENC_BIT(SIFT_CENC_STR_INLINE) | ENC_BIT(SIFT_CENC_BOOL_BITS) | ENC_BIT(SIFT_CENC_RLE) | ENC_BIT(SIFT_CENC_ALP) | \
					   ENC_BIT(SIFT_CENC_STR_VIEW) | ENC_BIT(SIFT_CENC_STR_FSST) | ENC_BIT(SIFT_CENC_STR_BLOCK))

typedef struct Job
{
	int			g;
	int			col;
	SiftColPred pred;
	SiftCfiltPred cp;
	const uint64 *live;
	const uint16 *lrows;
	uint16		nlrows;
	SiftCfiltResult want;
	uint64		mask[SIFT_CFILT_WORDS];
	int			memo_n;
} Job;

typedef struct Suite
{
	const GranuleFixture *fx;
	Job		  **jobs;
	int			njobs;
	SiftArena  *arena[WORKERS];
} Suite;

static uint64 rng_state = 0x9E3779B97F4A7C15ULL;
static uint64 live_sparse[SIFT_CFILT_WORDS],
			live_alt[SIFT_CFILT_WORDS];
static uint16 rows_sparse[FX_ROWS],
			rows_alt[FX_ROWS];
static uint16 nrows_sparse,
			nrows_alt;

static uint32
rnd(uint32 n)
{
	return (uint32) ((sift_splitmix_next(&rng_state) >> 11) % n);
}

static void
live_make(uint64 *bits, uint16 *rows, uint16 *nrows, int stride)
{
	for (int r = 0; r < FX_ROWS; r += stride)
	{
		bits[r >> 6] |= UINT64CONST(1) << (r & 63);
		rows[(*nrows)++] = r;
	}
}

static int
str_cmp(const char *a, uint32 alen, const char *b, uint32 blen)
{
	int			c = memcmp(a, b, Min(alen, blen));

	return c != 0 ? c : (alen > blen) - (alen < blen);
}

static bool
str_equal(const SiftColValue *v, const char *s, uint32 len)
{
	return v->len == len && memcmp(v->v.s, s, len) == 0;
}

static bool
str_hit(const SiftColPred *p, const char *s, uint32 len)
{
	const SiftColValue *v = p->vals;
	bool		in = false;

	for (int i = 0; i < p->nvals; i++)
		in |= str_equal(&v[i], s, len);
	switch (p->op)
	{
		case SIFT_COLOP_EQ:
		case SIFT_COLOP_IN:
			return in;
		case SIFT_COLOP_NE:
		case SIFT_COLOP_NOTIN:
			return !in;
		case SIFT_COLOP_LT:
			return str_cmp(s, len, v->v.s, v->len) < 0;
		case SIFT_COLOP_GE:
			return str_cmp(s, len, v->v.s, v->len) >= 0;
		case SIFT_COLOP_PREFIX:
			return len >= v->len && memcmp(s, v->v.s, v->len) == 0;
		case SIFT_COLOP_CONTAINS:
			return memmem(s, len, v->v.s, v->len) != NULL;
		default:
			return memmem(s, len, v->v.s, v->len) == NULL;
	}
}

static bool
num_hit(const SiftColPred *p, double f, int64 i, bool is_f8)
{
	const SiftColValue *v = p->vals;
	bool		in = false;

	for (int k = 0; k < p->nvals; k++)
		in |= is_f8 ? v[k].v.f == f : v[k].v.i == i;
	switch (p->op)
	{
		case SIFT_COLOP_EQ:
		case SIFT_COLOP_IN:
			return in;
		case SIFT_COLOP_NE:
		case SIFT_COLOP_NOTIN:
			return !in;
		case SIFT_COLOP_LT:
			return is_f8 ? f < v->v.f : i < v->v.i;
		case SIFT_COLOP_LE:
			return is_f8 ? f <= v->v.f : i <= v->v.i;
		case SIFT_COLOP_GT:
			return is_f8 ? f > v->v.f : i > v->v.i;
		default:
			return is_f8 ? f >= v->v.f : i >= v->v.i;
	}
}

static bool
row_expected(const Job *j, const FxRef *ref, SiftCellKind kind, int r)
{
	if (j->pred.op == SIFT_COLOP_ISNULL || j->pred.op == SIFT_COLOP_NOTNULL)
		return ref->isnull[r] == (j->pred.op == SIFT_COLOP_ISNULL);
	if (ref->isnull[r])
		return false;
	if (kind == SIFT_CELL_STR)
		return str_hit(&j->pred, ref->s[r].p, ref->s[r].len);
	return num_hit(&j->pred, kind == SIFT_CELL_F8 ? ref->f[r] : 0, kind == SIFT_CELL_INT ? ref->i[r] : 0, kind == SIFT_CELL_F8);
}

static bool
row_live(const Job *j, int r)
{
	return j->live == NULL || ((j->live[r >> 6] >> (r & 63)) & 1);
}

static bool
row_passes(SiftCfiltResult res, const uint64 *mask, int r)
{
	return res == SIFT_CFILT_ALL_TRUE || (res == SIFT_CFILT_BITS && ((mask[r >> 6] >> (r & 63)) & 1));
}

static void
check_masks_equal(const Job *j, SiftCfiltResult res, const uint64 *mask)
{
	SIFT_CHECK(res == j->want);
	if (res == SIFT_CFILT_BITS)
		for (int r = 0; r < FX_ROWS; r++)
			SIFT_CHECK(!row_live(j, r) || row_passes(res, mask, r) == row_passes(j->want, j->mask, r));
}

static void
check_semantics(const GranuleFixture *fx, const Job *j)
{
	const FxRef *ref = &fx->g[j->g].ref[j->col];
	SiftCellKind kind = fx->cols[j->col].kind;

	if (j->want == SIFT_CFILT_UNSUPPORTED)
		return;
	for (int r = 0; r < FX_ROWS; r++)
		SIFT_CHECK(!row_live(j, r) || row_passes(j->want, j->mask, r) == row_expected(j, ref, kind, r));
}

static SiftColValue *
values_alloc(int n)
{
	return palloc0(n * sizeof(SiftColValue));
}

static void
set_str(SiftColValue *v, const char *s, uint32 len)
{
	v->v.s = memcpy(palloc(len + 1), s, len);
	v->len = len;
}

static const SiftStrCell *
pick_str(const FxRef *ref)
{
	for (;;)
	{
		const SiftStrCell *c = &ref->s[rnd(FX_ROWS)];

		if (!ref->isnull[c - ref->s] && c->len >= 4)
			return c;
	}
}

static bool
has_value(const FxRef *ref, SiftCellKind kind)
{
	for (int r = 0; r < FX_ROWS; r++)
		if (!ref->isnull[r] && (kind != SIFT_CELL_STR || ref->s[r].len >= 4))
			return true;
	return false;
}

typedef struct Spec
{
	SiftColOp	op;
	int			nvals;
	int			pick;			/* what the constants are: 0 values of the column, 1 a piece of one, 2 bytes no value holds */
} Spec;

static const Spec str_specs[] = {
	{SIFT_COLOP_CONTAINS, 1, 1}, {SIFT_COLOP_CONTAINS, 1, 2}, {SIFT_COLOP_NOTCONTAINS, 1, 1}, {SIFT_COLOP_EQ, 1, 0}, {SIFT_COLOP_NE, 1, 0},
	{SIFT_COLOP_IN, 2, 0}, {SIFT_COLOP_IN, 9, 0}, {SIFT_COLOP_NOTIN, 3, 0}, {SIFT_COLOP_PREFIX, 1, 1}, {SIFT_COLOP_LT, 1, 0}, {SIFT_COLOP_GE, 1, 0},
	{SIFT_COLOP_ISNULL, 0, 0}, {SIFT_COLOP_NOTNULL, 0, 0}
};

static const Spec num_specs[] = {
	{SIFT_COLOP_EQ, 1, 0}, {SIFT_COLOP_NE, 1, 0}, {SIFT_COLOP_LT, 1, 0}, {SIFT_COLOP_LE, 1, 0}, {SIFT_COLOP_GT, 1, 0}, {SIFT_COLOP_GE, 1, 0},
	{SIFT_COLOP_IN, 2, 0}, {SIFT_COLOP_IN, SET_KEYS, 0}, {SIFT_COLOP_NOTIN, SET_KEYS, 0}, {SIFT_COLOP_ISNULL, 0, 0}, {SIFT_COLOP_NOTNULL, 0, 0}
};

static void
str_constants(const FxRef *ref, const Spec *sp, SiftColValue *vals)
{
	for (int k = 0; k < sp->nvals; k++)
	{
		const SiftStrCell *c = pick_str(ref);

		if (sp->pick == 0)
			set_str(&vals[k], c->p, c->len);
		else if (sp->pick == 1 && sp->op == SIFT_COLOP_PREFIX)
			set_str(&vals[k], c->p, 3);
		else if (sp->pick == 1)
			set_str(&vals[k], c->p + rnd(c->len - 3), 4);
		else
			set_str(&vals[k], "\x01\x02\x03\x01", 4);
	}
}

static void
num_constants(const FxRef *ref, SiftCellKind kind, const Spec *sp, SiftColValue *vals)
{
	for (int k = 0; k < sp->nvals; k++)
	{
		int			r = rnd(FX_ROWS);

		while (ref->isnull[r])
			r = rnd(FX_ROWS);
		if (kind == SIFT_CELL_F8)
			vals[k].v.f = ref->f[r];
		else
			vals[k].v.i = ref->i[r];
	}
}

static uint64 encs_filtered;

static uint16
chunk_enc(const GranuleFixture *fx, const Job *j)
{
	SiftChunk	chunk;
	uint16		enc;

	sift_chunk_open(&fx->g[j->g].view, j->col + 1, &chunk);
	enc = chunk.enc;
	sift_chunk_close(&chunk);
	return enc;
}

/* A filter keeps decoded strings for the view. Sparse reads of framed blocks decode and release each selected frame. */
static int
expect_memo(const GranuleFixture *fx, const Job *j)
{
	const FxRef *ref = &fx->g[j->g].ref[j->col];
	SiftColOp	op = j->pred.op;
	SiftChunk	chunk;
	uint16		enc;
	bool		framed_sparse;
	int			live_nn = 0;

	if (j->want == SIFT_CFILT_UNSUPPORTED)
		return 0;
	for (int r = 0; r < FX_ROWS; r++)
		live_nn += row_live(j, r) && !ref->isnull[r];
	sift_chunk_open(&fx->g[j->g].view, j->col + 1, &chunk);
	enc = chunk.enc;
	framed_sparse = enc == SIFT_CENC_STR_BLOCK && live_nn * 8 < chunk.nnonnull && sift_chunk_framed(&chunk);
	sift_chunk_close(&chunk);
	encs_filtered |= ENC_BIT(enc);
	if (live_nn == 0 || framed_sparse)
		return 0;
	if (enc == SIFT_CENC_STR_BLOCK)
		return op == SIFT_COLOP_CONTAINS || op == SIFT_COLOP_NOTCONTAINS || op == SIFT_COLOP_NE;
	return enc == SIFT_CENC_STR_FSST && (op == SIFT_COLOP_CONTAINS || op == SIFT_COLOP_NOTCONTAINS);
}

static void
job_add(Suite *s, int *cap, int g, int col, const Spec *sp, int variant)
{
	const GranuleFixture *fx = s->fx;
	const FxRef *ref = &fx->g[g].ref[col];
	SiftCellKind kind = fx->cols[col].kind;
	SiftColValue *vals = values_alloc(Max(sp->nvals, 1));
	Job		   *j = palloc0(sizeof(Job));

	if (ref->n != FX_ROWS || (sp->nvals > 0 && !has_value(ref, kind)))
		return;
	if (kind == SIFT_CELL_STR)
		str_constants(ref, sp, vals);
	else
		num_constants(ref, kind, sp, vals);
	j->g = g;
	j->col = col;
	j->pred = (SiftColPred) {.col = col,.op = sp->op,.nvals = sp->nvals,.vals = vals};
	if (!sift_cfilt_compile(&j->cp, &fx->defs[col], &j->pred))
		return;
	j->live = variant == 1 ? live_sparse : variant == 2 ? live_alt : NULL;
	j->lrows = variant == 1 ? rows_sparse : variant == 2 ? rows_alt : NULL;
	j->nlrows = variant == 1 ? nrows_sparse : variant == 2 ? nrows_alt : FX_ROWS;
	j->want = sift_granule_filter_compressed_live(&fx->g[g].view, &j->cp, j->live, j->mask);
	check_semantics(fx, j);
	j->memo_n = expect_memo(fx, j);
	if (s->njobs == *cap)
	{
		*cap *= 2;
		s->jobs = repalloc(s->jobs, *cap * sizeof(Job *));
	}
	s->jobs[s->njobs++] = j;
}

static void
jobs_build(Suite *s)
{
	int			cap = 256;

	s->jobs = palloc(cap * sizeof(Job *));
	live_make(live_sparse, rows_sparse, &nrows_sparse, 17);
	live_make(live_alt, rows_alt, &nrows_alt, 2);
	for (int g = 0; g < s->fx->ngranules; g++)
		for (int c = 0; c < s->fx->ncols; c++)
		{
			SiftCellKind kind = s->fx->cols[c].kind;
			int			n = kind == SIFT_CELL_STR ? lengthof(str_specs) : lengthof(num_specs);

			for (int k = 0; k < n; k++)
				job_add(s, &cap, g, c, kind == SIFT_CELL_STR ? &str_specs[k] : &num_specs[k], (g + c + k) % 3);
		}
}

typedef struct MemoCheck
{
	const Suite *s;
	const Job  *j;
	const SiftStrMemo *memo;
	SiftStrCell *out;
	bool		found;
} MemoCheck;

static bool
memo_strs_a(SiftArena *a, SiftErr *err, MemoCheck *m)
{
	SIFT_ARENA_TRY(a, err)
		m->found = sift_cfstr_memo_strs_in(m->memo, &m->s->fx->g[m->j->g].view, m->j->col, m->j->lrows, m->j->nlrows, m->out);
	SIFT_ARENA_END
}

static void
check_memo(const Suite *s, const Job *j, SiftArena *a, const SiftStrMemo *memo)
{
	SiftStrCell out[FX_ROWS];
	MemoCheck	m = {s, j, memo, out};
	SiftErr		err;
	const FxRef *ref = &s->fx->g[j->g].ref[j->col];

	SIFT_CHECK(memo->n == j->memo_n);
	if (memo->n == 0)
		return;
	SIFT_CHECK(memo_strs_a(a, &err, &m) && m.found);
	for (int k = 0; k < j->nlrows; k++)
	{
		int			r = j->lrows != NULL ? j->lrows[k] : k;

		SIFT_CHECK(out[k].isnull == ref->isnull[r]);
		SIFT_CHECK(out[k].isnull || (out[k].len == ref->s[r].len && memcmp(out[k].p, ref->s[r].p, out[k].len) == 0));
	}
}

static void
filter_worker(void *arg, int w)
{
	Suite	   *s = arg;
	SiftArena  *a = s->arena[w];

	for (int k = 0; k < s->njobs; k++)
	{
		const Job  *j = s->jobs[(k + w * (s->njobs / WORKERS)) % s->njobs];
		SiftStrMemo memo = {0};
		SiftErr		err;
		SiftCfiltResult res;
		uint64		mask[SIFT_CFILT_WORDS];

		sift_arena_reset(a);
		SIFT_CHECK(sift_granule_filter_compressed_live_a(a, &err, &memo, &s->fx->g[j->g].view, &j->cp, j->live, mask, &res));
		check_masks_equal(j, res, mask);
		check_memo(s, j, a, &memo);
	}
	sift_colz_thread_fini();
}

typedef struct Trial
{
	const Job  *job;
	SiftGranuleView view;
	bool		ok[WORKERS];
	SiftErr		err[WORKERS];
	SiftCfiltResult res[WORKERS];
	uint64		mask[WORKERS][SIFT_CFILT_WORDS];
	SiftCfiltResult pg_res;
	uint64		pg_mask[SIFT_CFILT_WORDS];
} Trial;

typedef struct Trials
{
	Trial	   *t;
	int			n;
	SiftArena  *arena[WORKERS];
} Trials;

static void
trial_worker(void *arg, int w)
{
	Trials	   *ts = arg;

	for (int i = 0; i < ts->n; i++)
	{
		Trial	   *t = &ts->t[i];
		SiftStrMemo memo = {0};

		sift_arena_reset(ts->arena[w]);
		t->ok[w] = sift_granule_filter_compressed_live_a(ts->arena[w], &t->err[w], &memo, &t->view, &t->job->cp, t->job->live, t->mask[w], &t->res[w]);
	}
	sift_colz_thread_fini();
}

static void
trial_backend(void *arg)
{
	Trial	   *t = arg;

	t->pg_res = sift_granule_filter_compressed_live(&t->view, &t->job->cp, t->job->live, t->pg_mask);
}

/* A copy of the record of the granule of the job with 16 bytes of the body of the column (or of its wrapper) overwritten */
static SiftGranuleView
damaged_view(const GranuleFixture *fx, const Job *j, int where)
{
	const FxGranule *g = &fx->g[j->g];
	const SiftChunkRef *ref = &g->view.hdr->chunks[j->col + 1];
	SiftGranuleView v = g->view;
	SiftChunk	c;
	char	   *rec = memcpy(palloc(g->len), g->rec, g->len);
	uint32		at,
				room;

	sift_chunk_open(&g->view, j->col + 1, &c);
	if (ref->flags & SIFT_CHUNK_COMPRESSED)
	{
		at = ref->off + (where ? ref->len / 2 : 8);
		room = ref->len - (where ? ref->len / 2 : 8);
	}
	else
	{
		at = ref->off + (uint32) (c.body - c.raw) + (where ? c.body_len / 2 : 0);
		room = c.body_len - (where ? c.body_len / 2 : 0);
	}
	sift_chunk_close(&c);
	memset(rec + at, 0xFF, Min(16, room));
	v.rec = rec;
	v.hdr = (const SiftGranuleHeader *) rec;
	return v;
}

static bool
damageable(const GranuleFixture *fx, const Job *j)
{
	uint16		enc = chunk_enc(fx, j);

	return j->want != SIFT_CFILT_UNSUPPORTED && j->pred.op != SIFT_COLOP_ISNULL && j->pred.op != SIFT_COLOP_NOTNULL && enc != SIFT_CENC_INT_CONST && enc != SIFT_CENC_BOOL_BITS &&
		enc != SIFT_CENC_ALL_NULL;
}

static Trials
trials_make(const Suite *s, bool damage)
{
	Trials		ts = {.t = palloc0(s->njobs * 2 * sizeof(Trial))};
	bool	   *seen = palloc0(s->fx->ngranules * s->fx->ncols * sizeof(bool));

	for (int i = 0; i < s->njobs; i++)
	{
		const Job  *j = s->jobs[i];

		if (seen[j->g * s->fx->ncols + j->col] || (damage && !damageable(s->fx, j)))
			continue;
		seen[j->g * s->fx->ncols + j->col] = true;
		for (int where = 0; where < (damage ? 2 : 1); where++)
			ts.t[ts.n++] = (Trial) {.job = j,.view = damage ? damaged_view(s->fx, j, where) : s->fx->g[j->g].view};
	}
	return ts;
}

static void
trials_run(Trials *ts, size_t arena_bytes)
{
	for (int w = 0; w < WORKERS; w++)
		ts->arena[w] = sift_arena_create(CurrentMemoryContext, arena_bytes);
	unit_run_workers(WORKERS, trial_worker, ts);
}

static void
check_same_mask(const Job *j, SiftCfiltResult res, const uint64 *mask, SiftCfiltResult want, const uint64 *want_mask)
{
	SIFT_CHECK(res == want);
	for (int r = 0; r < FX_ROWS && res == SIFT_CFILT_BITS; r++)
		SIFT_CHECK(!row_live(j, r) || row_passes(res, mask, r) == row_passes(want, want_mask, r));
}

static SiftErrCode
worker_code(int sqlstate)
{
	return sqlstate == ERRCODE_FEATURE_NOT_SUPPORTED ? SIFT_ERR_UNSUPPORTED : SIFT_ERR_CORRUPT;
}

/* A damaged chunk is what the backend path makes of it: the same result, or the same error as data, corrupt or unsupported (a worker never raises it) */
static void
test_damage(const Suite *s)
{
	Trials		ts = trials_make(s, true);
	int			errors = 0;

	trials_run(&ts, ARENA_BYTES);
	for (int i = 0; i < ts.n; i++)
	{
		Trial	   *t = &ts.t[i];
		bool		backend_ok = pgshim_try(trial_backend, t);

		for (int w = 0; w < (WORKERS); w++)
		{
			SIFT_CHECK(t->ok[w] == backend_ok);
			if (!backend_ok)
				SIFT_CHECK(t->err[w].code == worker_code(pgshim_sqlstate) && strncmp(t->err[w].msg, pgshim_errmsg, sizeof(t->err[w].msg) - 1) == 0);
			else
				check_same_mask(t->job, t->res[w], t->mask[w], t->pg_res, t->pg_mask);
		}
		SIFT_CHECK(backend_ok || pgshim_sqlstate == ERRCODE_DATA_CORRUPTED || pgshim_sqlstate == ERRCODE_FEATURE_NOT_SUPPORTED);
		errors += !backend_ok;
	}
	SIFT_CHECK(errors > 0);
	printf("test_filter: %d damaged chunks, %d are errors as data\n", ts.n, errors);
}

/* An arena too small for what a filter allocates is SIFT_ERR_ARENA_FULL for the leader to take over, and the filters that allocate nothing still run */
static void
test_arena_full(const Suite *s)
{
	Trials		ts = trials_make(s, false);
	int			full = 0;

	trials_run(&ts, 256);
	for (int i = 0; i < ts.n; i++)
	{
		const Trial *t = &ts.t[i];

		for (int w = 0; w < (WORKERS); w++)
		{
			if (t->ok[w])
				check_same_mask(t->job, t->res[w], t->mask[w], t->job->want, t->job->mask);
			else
				SIFT_CHECK(t->err[w].code == SIFT_ERR_ARENA_FULL && t->err[w].arg0 > (t->err[w].arg1 & ~(SIFT_ARENA_ALIGN - 1)));
		}
		full += !t->ok[0];
	}
	SIFT_CHECK(full > 0);
	printf("test_filter: %d of %d (granule, column) filters need more than 256 bytes\n", full, ts.n);
}

/* The distinct levels the CPU runs, by the kernel tables they pick (the dispatch of tools/colcodec/ccshim.c) */
static int
levels(SiftSimdLevel lv[3])
{
	int			n = 0;

	for (int l = SIFT_SIMD_SCALAR; l <= (int) sift_cpu.detected; l++)
		if (!n || sift_cc_kernels_for(l) != sift_cc_kernels_for(lv[n - 1]) || sift_col_kernels_for(l) != sift_col_kernels_for(lv[n - 1]) ||
			(l >= SIFT_SIMD_AVX2) != (lv[n - 1] >= SIFT_SIMD_AVX2))
			lv[n++] = l;
	return n;
}

static void
level_use(SiftSimdLevel l)
{
	sift_cpu.active = l;
	sift_cck = sift_cc_kernels_for(l);
	sift_colk = sift_col_kernels_for(l);
	sift_cf_simd = sift_cf_simd_for(l); sift_like_simd = sift_like_simd_for(l);
}

/* ---- the kernels on the chunks of the codec: sets and ranges of keys, on every node the writer makes of five shapes of keys and six policies ---- */

#define CC_ROWS		3000
#define CC_TESTS	8

typedef struct CcCase
{
	SiftCc	   *cc;
	int64	   *keys;
	SiftCfTest	tests[CC_TESTS];
	bool		handled[CC_TESTS];
	uint64	   *want[CC_TESTS];
} CcCase;

typedef struct CcSuite
{
	CcCase	   *cases;
	int			n;
	SiftArena  *arena[WORKERS];
} CcSuite;

static void
cc_keys(int shape, int64 *k)
{
	for (int i = 0; i < CC_ROWS; i++)
		switch (shape)
		{
			case 0:
				k[i] = 7 + 3 * (int64) i;
				break;
			case 1:
				k[i] = rnd(1000);
				break;
			case 2:
				k[i] = 5000 + (i / 50) % 7 * 11;
				break;
			case 3:
				k[i] = ((int64) rnd(20) + 1) * 1000003 - 4000000000LL;
				break;
			default:
				k[i] = 42;
		}
}

static bool
key_in_set(const SiftCfTest *t, int64 key)
{
	for (uint32 i = 0; i < t->nset; i++)
		if (t->set[i] == key)
			return true;
	return false;
}

static bool
key_passes(const SiftCfTest *t, int64 key)
{
	bool		in = t->kind == SIFT_CFT_SET || t->kind == SIFT_CFT_NSET ? key_in_set(t, key) : key >= t->lo && key <= t->hi;

	return t->kind == SIFT_CFT_NSET || t->kind == SIFT_CFT_NRANGE ? !in : in;
}

static int
cmp_i64(const void *a, const void *b)
{
	int64		x = *(const int64 *) a,
				y = *(const int64 *) b;

	return (x > y) - (x < y);
}

static int
unique_i64(int64 *v, int n)
{
	int			m = 0;

	for (int i = 0; i < n; i++)
		if (m == 0 || v[i] != v[m - 1])
			v[m++] = v[i];
	return m;
}

static void
cc_tests(CcCase *c)
{
	for (int t = 0; t < CC_TESTS; t++)
	{
		SiftCfTest *ct = &c->tests[t];
		int64	   *set = palloc(40 * sizeof(int64));
		int			n = 12 + rnd(28);

		for (int i = 0; i < n; i++)
			set[i] = i % 3 == 0 ? c->keys[rnd(CC_ROWS)] : c->keys[rnd(CC_ROWS)] + (int64) rnd(5) - 2;
		qsort(set, n, sizeof(int64), cmp_i64);
		n = unique_i64(set, n);
		ct->kind = (SiftCfKind[]) {SIFT_CFT_SET, SIFT_CFT_NSET, SIFT_CFT_RANGE, SIFT_CFT_NRANGE}[t % 4];
		ct->set = set;
		ct->nset = n;
		ct->lo = c->keys[rnd(CC_ROWS)] - rnd(3);
		ct->hi = ct->lo + (int64) rnd(300);
		c->want[t] = palloc0(SIFT_COL_NWORDS(CC_ROWS) * sizeof(uint64));
		c->handled[t] = sift_cf_cc_filter(c->cc, ct, c->want[t]);
		for (int i = 0; i < CC_ROWS && c->handled[t]; i++)
			SIFT_CHECK(key_passes(ct, c->keys[i]) == ((c->want[t][i >> 6] >> (i & 63)) & 1));
	}
}

static void
cc_worker(void *arg, int w)
{
	CcSuite    *s = arg;
	SiftArena  *a = s->arena[w];
	for (int i = 0; i < s->n; i++)
		for (int t = 0; t < CC_TESTS; t++)
		{
			const CcCase *c = &s->cases[i];
			uint64		bits[SIFT_COL_NWORDS(CC_ROWS)];
			SiftErr		err;
			bool		handled;

			sift_arena_reset(a);
			SIFT_CHECK(sift_cf_cc_filter_a(a, &err, c->cc, &c->tests[t], bits, &handled));
			SIFT_CHECK(handled == c->handled[t] && (!handled || memcmp(bits, c->want[t], sizeof(bits)) == 0));
		}
	sift_colz_thread_fini();
}

static void
test_cc_kernels(void)
{
	static const char *const policies[] = {"auto", "for", "delta", "rle", "dict", "for+zstd"};
	CcSuite		s = {.cases = palloc0(5 * lengthof(policies) * sizeof(CcCase))};
	uint64		traps = sift_test_trap_count();
	SiftSimdLevel lv[3];
	int			nlv = levels(lv),
				handled = 0;

	level_use(lv[0]);
	for (int shape = 0; shape < 5; shape++)
		for (int p = 0; p < (int) lengthof(policies); p++)
		{
			CcCase	   *c = &s.cases[s.n];
			SiftCcPolicy pol;
			StringInfoData blob;

			SIFT_CHECK(sift_cc_policy_parse(policies[p], &pol) == NULL);
			c->keys = palloc(CC_ROWS * sizeof(int64));
			cc_keys(shape, c->keys);
			initStringInfo(&blob);
			sift_cc_encode(&blob, SIFT_CC_INT, c->keys, CC_ROWS, NULL, &pol, NULL);
			c->cc = sift_cc_open(CurrentMemoryContext, (const uint8 *) blob.data, blob.len, true);
			cc_tests(c);
			for (int t = 0; t < CC_TESTS; t++)
				handled += c->handled[t];
			s.n++;
		}
	SIFT_CHECK(handled > 0);
	for (int w = 0; w < WORKERS; w++)
		s.arena[w] = sift_arena_create(CurrentMemoryContext, ARENA_BYTES);
	for (int i = 0; i < nlv; i++)
	{
		level_use(lv[i]);
		unit_run_workers(WORKERS, cc_worker, &s);
	}
	SIFT_CHECK(sift_test_trap_count() == traps);
	printf("test_filter: %d chunks of the codec x %d tests, %d read by the kernels\n", s.n, CC_TESTS, handled);
}

/* ---- the string kernel on an opened chunk, with the strings it keeps ---- */

#define STR_CASES	160

typedef struct StrCase
{
	const Job  *job;
	SiftChunk	chunk;
	bool		handled;
	uint64		want[FX_ROWS / 64 + 8];
} StrCase;

typedef struct StrSuite
{
	StrCase	   *cases;
	int			n;
	SiftArena  *arena[WORKERS];
} StrSuite;

static bool
str_kernel_job(const GranuleFixture *fx, const Job *j)
{
	SiftColOp	op = j->pred.op;
	uint16		enc = chunk_enc(fx, j);

	return fx->cols[j->col].kind == SIFT_CELL_STR && (op == SIFT_COLOP_CONTAINS || op == SIFT_COLOP_NOTCONTAINS || op == SIFT_COLOP_NE) &&
		(enc == SIFT_CENC_STR_BLOCK || enc == SIFT_CENC_STR_FSST || enc == SIFT_CENC_STR_INLINE || enc == SIFT_CENC_STR_VIEW);
}

static void
str_worker(void *arg, int w)
{
	StrSuite   *ss = arg;

	for (int i = 0; i < ss->n; i++)
	{
		const StrCase *sc = &ss->cases[(i + w * (ss->n / WORKERS)) % ss->n];
		SiftStrMemo memo = {0};
		SiftErr		err;
		uint64		dense[FX_ROWS / 64 + 8];
		bool		handled;
		uint16		enc = sc->chunk.enc;

		sift_arena_reset(ss->arena[w]);
		SIFT_CHECK(sift_cfstr_bits_live_a(ss->arena[w], &err, &memo, &sc->job->cp, &sc->chunk, NULL, 0, dense, &handled));
		SIFT_CHECK(handled == sc->handled && (!handled || memcmp(dense, sc->want, (sc->chunk.nnonnull + 63) / 64 * 8) == 0));
		SIFT_CHECK(memo.n == (handled && (enc == SIFT_CENC_STR_BLOCK || enc == SIFT_CENC_STR_FSST)));
	}
	sift_colz_thread_fini();
}

static void
test_str_kernel(const Suite *s)
{
	StrSuite	ss = {.cases = palloc0(STR_CASES * sizeof(StrCase))};
	uint64		traps = sift_test_trap_count();
	int			kept = 0;

	for (int i = 0; i < s->njobs && ss.n < STR_CASES; i++)
	{
		const Job  *j = s->jobs[i];
		StrCase    *sc = &ss.cases[ss.n];

		if (!str_kernel_job(s->fx, j) || j->want == SIFT_CFILT_UNSUPPORTED)
			continue;
		sift_chunk_open(&s->fx->g[j->g].view, j->col + 1, &sc->chunk);
		sc->job = j;
		sc->handled = sift_cfstr_bits_live(&j->cp, &sc->chunk, NULL, 0, sc->want);
		kept += sc->handled && (sc->chunk.enc == SIFT_CENC_STR_BLOCK || sc->chunk.enc == SIFT_CENC_STR_FSST);
		ss.n++;
	}
	SIFT_CHECK(ss.n > 0 && kept > 0);
	for (int w = 0; w < WORKERS; w++)
		ss.arena[w] = sift_arena_create(CurrentMemoryContext, ARENA_BYTES);
	unit_run_workers(WORKERS, str_worker, &ss);
	SIFT_CHECK(sift_test_trap_count() == traps);
	printf("test_filter: %d string chunks on the kernel, %d keep their strings\n", ss.n, kept);
}

static void
test_levels(Suite *s)
{
	SiftSimdLevel lv[3];
	int			nlv = levels(lv);
	uint64		traps = sift_test_trap_count();

	for (int i = 0; i < nlv; i++)
	{
		level_use(lv[i]);
		unit_run_workers(WORKERS, filter_worker, s);
		printf("test_filter: level %d: %d filters x %d workers\n", (int) lv[i], s->njobs, WORKERS);
	}
	SIFT_CHECK(sift_test_trap_count() == traps);
	for (int w = 0; w < WORKERS; w++)
		SIFT_CHECK(s->arena[w]->high_water > 0 && s->arena[w]->high_water < ARENA_BYTES);
}

int
main(void)
{
	Suite		s = {0};
	int			bits = 0,
				kept = 0;

	granule_fixture_init();
	s.fx = granule_fixture_build(GRANULES, 7);
	for (int w = 0; w < WORKERS; w++)
		s.arena[w] = sift_arena_create(CurrentMemoryContext, ARENA_BYTES);
	jobs_build(&s);
	for (int i = 0; i < s.njobs; i++)
	{
		bits += s.jobs[i]->want == SIFT_CFILT_BITS;
		kept += s.jobs[i]->memo_n;
	}
	SIFT_CHECK(bits > 0 && kept > 0);
	SIFT_CHECK((encs_filtered & ENCS_REQUIRED) == ENCS_REQUIRED);
	printf("test_filter: %d filters (%d masks, %d keep strings)\n", s.njobs, bits, kept);
	test_levels(&s);
	printf("test_filter: high water of the 2 MB arena: %zu bytes\n", s.arena[0]->high_water);
	test_cc_kernels();
	test_str_kernel(&s);
	test_damage(&s);
	test_arena_full(&s);
	{
		static const int64 cyc[3] = {INT64CONST(-6148914691236517205), 0, INT64CONST(6148914691236517205)};
		static const int64 setvals[] = {INT64_MIN, INT64CONST(-6148914691236517205), 0, 1, 2, 3, 4, 5, 6, 7, 8, INT64CONST(6148914691236517205)};
		int64	   *dk = palloc(4096 * sizeof(int64));
		uint64		bits[SIFT_COL_NWORDS(4096)];

		for (int mode = 0; mode < 4; mode++)
		{
			uint32		n = mode == 2 ? 3072 : 4096;
			SiftCcPolicy pol;
			StringInfoData blob;
			SiftCc	   *cc;

			for (uint32 i = 0; i < n; i++)
				dk[i] = mode == 0 ? ((i & 1) ? INT64_MIN : 0) : mode <= 2 ? cyc[i % 3] :
					(i == 0 ? 0 : (int64) ((uint64) dk[i - 1] + (uint64) INT64_MIN + (i % 2 ? 0 : UINT64CONST(0xFFFFFFFF))));
			SIFT_CHECK(sift_cc_policy_parse("delta", &pol) == NULL);
			initStringInfo(&blob);
			sift_cc_encode(&blob, SIFT_CC_INT, dk, n, NULL, &pol, NULL);
			cc = sift_cc_open(CurrentMemoryContext, (const uint8 *) blob.data, blob.len, true);
			SiftCfTest	tests[] = {
				{.kind = SIFT_CFT_RANGE,.lo = 0,.hi = 0},
				{.kind = SIFT_CFT_RANGE,.lo = INT64_MIN,.hi = -1},
				{.kind = SIFT_CFT_NRANGE,.lo = 0,.hi = 0},
				{.kind = SIFT_CFT_SET,.set = setvals,.nset = lengthof(setvals)},
				{.kind = SIFT_CFT_NSET,.set = setvals,.nset = lengthof(setvals)},
			};
			for (size_t t = 0; t < lengthof(tests); t++)
			{
				SIFT_CHECK(sift_cf_cc_filter(cc, &tests[t], bits));
				for (uint32 i = 0; i < n; i++)
					SIFT_CHECK(key_passes(&tests[t], dk[i]) == ((bits[i >> 6] >> (i & 63)) & 1));
			}
			sift_cc_close(cc);
			pfree(blob.data);
		}
		{
			uint32		ndict = 910, off[911];
			uint8	   *buf = palloc(910 * 320), needle[180];
			uint64		match[16], maybe[16];
			size_t		pos = 0;

			for (uint32 i = 0; i < ndict; i++)
			{
				off[i] = (uint32) pos;
				if (i < 900)
				{
					memset(buf + pos, 'a', 150);
					pos += 150;
					pos += (size_t) sprintf((char *) buf + pos, "%u", i);
					memset(buf + pos, 'A', 150);
					pos += 150;
				}
				else
				{
					memset(buf + pos, i % 2 ? 'a' : 'A', 200);
					pos += 200;
				}
			}
			off[ndict] = (uint32) pos;
			memset(needle, 'a', sizeof(needle));
			for (int fold = 0; fold < 2; fold++)
			{
				SiftLikeNeedle nd;

				sift_like_needle_borrow(&nd, needle, sizeof(needle), fold != 0);
				SIFT_CHECK(sift_like_dict(&nd, ndict, off, buf, match, maybe) == (fold ? 10u : 5u));
				for (uint32 i = 0; i < ndict; i++)
					SIFT_CHECK(((match[i >> 6] >> (i & 63)) & 1) == (i >= 900 && (fold || (i % 2) == 1)));
			}
		}
	}
	sift_colz_thread_fini();
	granule_fixture_free((GranuleFixture *) s.fx);
	puts("test_filter: ok");
	return 0;
}
