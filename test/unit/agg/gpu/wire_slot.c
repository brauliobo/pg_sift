/*
 * test/unit/agg/gpu/wire_slot.c - wire staging budget, large-granule whole-job
 * submission (COUNT(DISTINCT) / FIN_TOPK), and > MaxAllocSize result streaming.
 */
#include "postgres.h"

#include <unistd.h>

#include "agg/gpu/slot.c"
#undef WAIT_SLICE_MS
#include "agg/gpu/worker.c"
#include "agg/gpu/scan.c"
#include "col/f2/gpu/plan.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

volatile sig_atomic_t InterruptPending = false;
sigjmp_buf *PG_exception_stack;
ErrorContextCallback *error_context_stack;
int			MyProcPid;
ProcNumber	MyProcNumber = 0;
static Latch latch;
struct Latch *MyLatch = &latch;
static PGPROC procs[2];
static PROC_HDR proc_hdr = {.allProcs = procs};
PROC_HDR   *ProcGlobal = &proc_hdr;

static SiftGpuShm *shm;
static uint8 mock_chunk_buf[65536];
static uint32 mock_chunk_len = 160;
static uint32 mock_dead[256];

/* ---- mock F2 granule loading ---- */

void
sift_lazy_granule_open(Relation rel, const SiftPart *part, uint32 g, SiftLazyGranule *out)
{
	memset(out, 0, sizeof(*out));
	out->gd.nrows = SIFT_VK_GRANULE_ROWS;
	out->gd.data_len = 64;
}

uint64
sift_lazy_granule_load(Relation rel, SiftLazyGranule *lg, const int *chunks, int nchunks)
{
	return 0;
}

SiftGranuleView
sift_granule_open_part(Relation rel, const SiftPart *part, const char *rec, uint32 len, const SiftGranuleDesc *gd)
{
	SiftGranuleView v = {0};

	return v;
}

bool
sift_gpu_chunk_fill(const SiftGranuleView *v, int phys, SiftCellKind kind, const SiftZone *z, SiftVkChunk *ch, const char **why)
{
	ch->bytes = mock_chunk_buf;
	ch->len = mock_chunk_len;
	ch->nrows = SIFT_VK_GRANULE_ROWS;
	ch->nnonnull = SIFT_VK_GRANULE_ROWS;
	ch->w = 8;
	return true;
}

/* ---- mock backend runtime ---- */

TimestampTz
GetCurrentTimestamp(void)
{
	return 1000;
}

void
ResetLatch(Latch *l)
{
}

void
SetLatch(Latch *l)
{
}

void
ProcessInterrupts(void)
{
}

void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}

static void
throw_error(void)
{
	pg_re_throw();
}

uint64_t
sift_vk_job_tables(const SiftVkJob *job)
{
	return job->mode == SIFT_VK_HASH ? (uint64_t) Max(job->est_groups, 1024) * 64 : 0;
}

/* ---- mock group folding ---- */

static int	mock_group_sentinel;
static uint64 folded_records;
static bool fold_verify_seq;
static bool fold_mismatch;
static int64 fold_last_key;

SiftAggGroup *
sift_agg_group_new(const SiftAggSpec *spec, MemoryContext cx, TupleDesc desc)
{
	return (SiftAggGroup *) &mock_group_sentinel;
}

void
sift_agg_group_free(SiftAggGroup *g)
{
}

const SiftAggStrIn *
sift_gpu_key_strings(const SiftGpuQuery *q, const SiftGpuPlan *p, const SiftGpuUnits *us, const SiftGpuUnit *u,
					 uint32 nkeys, const int *key_slot, const int64 *key, uint64 nulls, SiftAggStrIn *str)
{
	return NULL;
}

void
sift_agg_group_fold_rec(SiftAggGroup *g, const int64 *key, const SiftAggStrIn *str, uint64 key_nulls, const SiftAggAccIn *acc)
{
	if (fold_verify_seq)
	{
		int64		expect = (int64) folded_records;

		if (key == NULL || key[0] != expect || key_nulls != 0 || acc[0].n != expect + 1)
			fold_mismatch = true;
	}
	if (key != NULL)
		fold_last_key = key[0];
	folded_records++;
}

/* ---- mock worker state machine inside WaitLatch ---- */

typedef enum MockWorkerMode
{
	MOCK_OFF = 0,
	MOCK_WHOLE_JOB,
	MOCK_HUGE_STREAM
} MockWorkerMode;

static MockWorkerMode mock_mode = MOCK_OFF;
static uint32 mock_seen_ngran;
static SiftVkFinish mock_seen_finish;
static uint32 mock_req_pages;
static char *mock_req_buf;
static uint64 mock_req_off;
static uint32 mock_stream_ngroups;
static uint32 mock_stream_rec_words;
static uint64 mock_stream_off;

static void
fill_huge_page(char *stage, uint64 off, uint64 len)
{
	const uint64 rec_bytes = (uint64) mock_stream_rec_words * 8;
	uint64		pos = off;
	char	   *dst = stage;
	uint64		rem = len;

	while (rem > 0)
	{
		uint64		idx = pos / rec_bytes;
		uint64		in_rec = pos % rec_bytes;
		int64		rec[8];
		uint64		take = Min(rem, rec_bytes - in_rec);

		rec[0] = (int64) idx;		/* key[0] */
		rec[1] = 0;					/* key nulls */
		rec[2] = 1;					/* rows */
		rec[3] = (int64) idx + 1;	/* agg0: COUNT */
		rec[4] = 0;
		rec[5] = 0;
		memcpy(dst, (const char *) rec + in_rec, take);
		dst += take;
		pos += take;
		rem -= take;
	}
}

int
WaitLatch(Latch *l, int events, long timeout, uint32 wait_event_info)
{
	SiftGpuSlot *s = &shm->slot[0];
	uint64		w = sift_gpu_slot_read(s);
	uint32		gen = sift_gpu_slot_gen(w);
	SiftGpuSlotState st = sift_gpu_slot_state(w);
	char	   *stage = sift_gpu_stage(shm, 0);

	if (mock_mode == MOCK_OFF || (st != SIFT_GPU_S_SUBMITTED && st != SIFT_GPU_S_RUNNING))
		return WL_TIMEOUT;

	if (s->kind == SIFT_GPU_REQ_RESIDENT)
	{
		uint8	   *out = (uint8 *) stage + ALIGN8((Size) s->nkeys * sizeof(SiftVkKey));

		memset(out, 1, s->nkeys);
		s->status = SIFT_VK_OK;
		sift_gpu_slot_finish(s, gen, st);
		return WL_TIMEOUT;
	}

	if (mock_mode == MOCK_WHOLE_JOB)
	{
		char	   *buf = stage;

		if (s->job.wire_bytes > SIFT_GPU_STAGE_BYTES)
		{
			uint64		total = s->job.wire_bytes;
			uint64		n;

			if (st == SIFT_GPU_S_SUBMITTED)
			{
				free(mock_req_buf);
				mock_req_buf = malloc(total);
				SIFT_CHECK(mock_req_buf != NULL);
				mock_req_off = 0;
				mock_req_pages = 0;
			}
			n = Min(total - mock_req_off, SIFT_GPU_STAGE_BYTES);
			memcpy(mock_req_buf + mock_req_off, stage, n);
			mock_req_off += n;
			mock_req_pages++;
			if (mock_req_off < total)
			{
				sift_gpu_slot_set(s, gen, SIFT_GPU_S_REQ_PAGE);
				return WL_TIMEOUT;
			}
			buf = mock_req_buf;
		}
		{
			SiftVkJob	u = wire_unpack(buf, &s->job);

			mock_seen_ngran = u.ngran;
			mock_seen_finish = u.finish;
			for (uint32 g = 0; g < u.ngran; g++)
			{
				SIFT_CHECK(u.gran[g].id == g && u.gran[g].nrows == SIFT_VK_GRANULE_ROWS);
				SIFT_CHECK(u.gran[g].dead != NULL);
				for (uint32 c = 0; c < u.ncols; c++)
					SIFT_CHECK(u.gran[g].col[c] != NULL && u.gran[g].col[c]->key.granule_id == g);
			}
			s->status = SIFT_VK_OK;
			s->res = (SiftVkResult) {.batches = 1};
			if (u.finish == SIFT_VK_FIN_COUNT)
			{
				s->res.distinct = (uint64) u.ngran * 7;
				s->acc_bytes = 0;
				s->cand_bytes = 0;
			}
			else
			{
				int64	   *out = (int64 *) stage;
				uint32		k = Min(u.topk.k, 10u);

				s->res.ngroups = k;
				s->res.rec_words = 6;
				s->res.acc_words = k * 6;
				s->acc_bytes = (uint64) s->res.acc_words * 8;
				s->cand_bytes = 0;
				for (uint32 i = 0; i < k; i++)
				{
					out[i * 6 + 0] = (int64) i;
					out[i * 6 + 1] = 0;
					out[i * 6 + 2] = 1;
					out[i * 6 + 3] = (int64) i + 1;
					out[i * 6 + 4] = 0;
					out[i * 6 + 5] = 0;
				}
			}
		}
		sift_gpu_slot_finish(s, gen, st);
		return WL_TIMEOUT;
	}

	if (mock_mode == MOCK_HUGE_STREAM)
	{
		uint64		total = (uint64) mock_stream_ngroups * mock_stream_rec_words * 8;
		uint64		n = Min(total - mock_stream_off, SIFT_GPU_STAGE_BYTES);

		s->status = SIFT_VK_OK;
		s->res = (SiftVkResult) {.ngroups = mock_stream_ngroups, .rec_words = mock_stream_rec_words,
			.acc_words = mock_stream_ngroups * mock_stream_rec_words, .batches = 1};
		s->acc_bytes = total;
		s->cand_bytes = 0;
		fill_huge_page(stage, mock_stream_off, n);
		mock_stream_off += n;
		if (mock_stream_off < total)
			sift_gpu_slot_set(s, gen, SIFT_GPU_S_PAGE);
		else
			sift_gpu_slot_finish(s, gen, st);
		return WL_TIMEOUT;
	}

	return WL_TIMEOUT;
}

static void
fresh_shm(void)
{
	memset(shm, 0, sizeof(SiftGpuShm));
	pg_atomic_write_u32(&shm->worker_state, SIFT_GPU_W_READY);
	pg_atomic_write_u32(&shm->worker_pid, (uint32) MyProcPid);
	pg_atomic_write_u64(&shm->heartbeat_us, 1000);
}

/* ---- synthetic F2 plan builder ---- */

typedef struct TestPlan
{
	SiftGpuPlan plan;
	Priv		priv;
	SiftF2Store store;
	SiftCellKind kinds[SIFT_VK_MAXCOLS];
	SiftF2PartPin pin;
	PlanPart	part;
	SiftZone   *zones[SIFT_VK_MAXCOLS];
} TestPlan;

static void
test_tab_key(const SiftGpuPlan *p, uint32 g0, uint32 g1, SiftVkTabKey *out)
{
	memset(out, 0, sizeof(*out));
}

static const SiftGpuOps test_gpu_ops = {
	.load = sift_gpu_f2_load,
	.unload = sift_gpu_f2_unload,
	.tab_key = test_tab_key,
};

static void
build_test_plan(TestPlan *tp, uint32 ngran, uint32 ncols, bool with_dead)
{
	memset(tp, 0, sizeof(*tp));
	tp->plan.ncols = ncols;
	tp->plan.ngran = ngran;
	tp->plan.rows = (uint64) ngran * SIFT_VK_GRANULE_ROWS;
	tp->plan.ops = &test_gpu_ops;
	tp->plan.priv = &tp->priv;
	tp->plan.gran = palloc0(ngran * sizeof(SiftVkGranule));
	tp->plan.chunk = palloc0((Size) ngran * ncols * sizeof(SiftVkChunk));
	tp->plan.est_chunk = palloc0(ngran * sizeof(uint32));

	tp->store.kinds = tp->kinds;
	tp->priv.store = &tp->store;
	tp->priv.load_cx = CurrentMemoryContext;
	tp->priv.npart = 1;
	tp->priv.part = &tp->part;
	tp->priv.part_of = palloc0(ngran * sizeof(uint32));
	tp->priv.local = palloc0(ngran * sizeof(uint32));
	tp->priv.loaded_lo = ngran;
	tp->part.pin = &tp->pin;
	tp->part.ng = ngran;
	tp->part.nsel = ngran;
	for (uint32 c = 0; c < ncols; c++)
	{
		tp->kinds[c] = SIFT_CELL_F8;
		tp->priv.leaf[c] = (int) c;
		tp->part.phys[c] = c;
		tp->zones[c] = palloc0(ngran * sizeof(SiftZone));
		tp->part.zone[c] = tp->zones[c];
	}
	for (uint32 g = 0; g < ngran; g++)
	{
		tp->priv.part_of[g] = 0;
		tp->priv.local[g] = g;
		tp->plan.est_chunk[g] = 4096;
		tp->plan.gran[g].id = g;
		tp->plan.gran[g].nrows = SIFT_VK_GRANULE_ROWS;
		tp->plan.gran[g].dead = with_dead ? mock_dead : NULL;
		for (uint32 c = 0; c < ncols; c++)
		{
			SiftVkChunk *ch = &tp->plan.chunk[(uint64) g * ncols + c];

			ch->key.part_id = 1;
			ch->key.col_id = c;
			ch->key.granule_id = g;
			tp->plan.gran[g].col[c] = ch;
		}
	}
}

/*
 * Test 1 (T4-9): wide columns (16 cols) + dead bitmaps + unaligned / large /
 * resident granules must never let sift_gpu_f2_load hand wire_pack > 4 MiB.
 */
static void
test_wire_pack_metadata_budget(void)
{
	SiftGpuConn conn = {.shm = shm, .rcx = CurrentMemoryContext};
	char	   *stage = sift_gpu_stage(shm, 0);
	uint32		ops[32 * SIFT_VK_OP_WORDS] = {0};
	uint32		pool[4096] = {0};
	uint64		fixed = ALIGN8((Size) 32 * SIFT_VK_OP_WORDS * 4) + ALIGN8((Size) 4096 * 4);
	uint64		budget = sift_gpu_conn_batch_bytes(&conn);

	if (budget > fixed)
		budget -= fixed;

	/* 1A: 16 wide cols + dead bitmaps + small cold chunks (metadata dominates) */
	{
		TestPlan	tp;
		uint32		g0 = 0,
					g1 = 0,
					batches = 0;

		mock_chunk_len = 161;	/* unaligned to exercise ALIGN8 */
		build_test_plan(&tp, 1400, SIFT_VK_MAXCOLS, true);
		while (g0 < tp.plan.ngran)
		{
			const char *why = NULL;
			SiftGpuWireJob wj = {0};
			SiftVkJob	job = {.ncols = SIFT_VK_MAXCOLS, .gran = &tp.plan.gran[g0],
				.nops = 32, .ops = ops, .npool = 4096, .pool = pool};

			SIFT_CHECK(sift_gpu_f2_load(&tp.plan, g0, tp.plan.ngran, budget, NULL, &g1, &why));
			SIFT_CHECK(g1 > g0);
			job.ngran = g1 - g0;
			SIFT_CHECK(sift_gpu_wire_pack(stage, &wj, &job, &why));
			sift_gpu_f2_unload(&tp.plan);
			g0 = g1;
			batches++;
		}
		SIFT_CHECK(batches >= 2);
	}

	/* 1B: pre-check before appending a large (~1 MiB) granule */
	{
		TestPlan	tp;
		uint32		g0 = 0,
					g1 = 0,
					batches = 0;

		mock_chunk_len = 65500;	/* 16 * 65504 + 2512 = 1.05 MiB per granule (max 3 per 4 MiB page) */
		build_test_plan(&tp, 8, SIFT_VK_MAXCOLS, true);
		while (g0 < tp.plan.ngran)
		{
			const char *why = NULL;
			SiftGpuWireJob wj = {0};
			SiftVkJob	job = {.ncols = SIFT_VK_MAXCOLS, .gran = &tp.plan.gran[g0],
				.nops = 32, .ops = ops, .npool = 4096, .pool = pool};

			SIFT_CHECK(sift_gpu_f2_load(&tp.plan, g0, tp.plan.ngran, budget, NULL, &g1, &why));
			SIFT_CHECK(g1 > g0);
			job.ngran = g1 - g0;
			SIFT_CHECK(sift_gpu_wire_pack(stage, &wj, &job, &why));
			sift_gpu_f2_unload(&tp.plan);
			g0 = g1;
			batches++;
		}
		SIFT_CHECK(batches >= 3);
	}

	/* 1C: all chunks resident, 2000 granules * (80 + 16*88 + 1024) = 5.02 MiB */
	{
		TestPlan	tp;
		uint8	   *res = palloc((Size) 2000 * SIFT_VK_MAXCOLS);
		uint32		g0 = 0,
					g1 = 0,
					batches = 0;

		memset(res, 1, (Size) 2000 * SIFT_VK_MAXCOLS);
		build_test_plan(&tp, 2000, SIFT_VK_MAXCOLS, true);
		while (g0 < tp.plan.ngran)
		{
			const char *why = NULL;
			SiftGpuWireJob wj = {0};
			SiftVkJob	job = {.ncols = SIFT_VK_MAXCOLS, .gran = &tp.plan.gran[g0],
				.nops = 32, .ops = ops, .npool = 4096, .pool = pool};

			SIFT_CHECK(sift_gpu_f2_load(&tp.plan, g0, tp.plan.ngran, budget, res, &g1, &why));
			SIFT_CHECK(g1 > g0);
			job.ngran = g1 - g0;
			SIFT_CHECK(sift_gpu_wire_pack(stage, &wj, &job, &why));
			sift_gpu_f2_unload(&tp.plan);
			g0 = g1;
			batches++;
		}
		SIFT_CHECK(batches >= 2);
	}
	pgshim_reset();
}

/*
 * Test 2 (T4-9): > 1024 granules on the shared worker must not disable
 * COUNT(DISTINCT) or FIN_TOPK, and run_whole must submit all 2048 granules
 * cleanly even when wire metadata exceeds 4 MiB.
 */
static void
test_over_1024_granules_distinct_and_topk(void)
{
	const uint32 ngran = 2048;
	TestPlan	tp;
	SiftAggSpec spec = {.naggs = 1, .nkeys = 1};
	SiftGpuQuery q = {.spec = &spec, .ncols = SIFT_VK_MAXCOLS};
	SiftGpuRun	run = {0};
	SiftGpuEmit em = {0};
	SiftGpuConn conn = {.shm = shm, .rcx = CurrentMemoryContext, .caps = {.table_bytes = (uint64) 64 << 20}};
	uint32		ops[SIFT_VK_OP_WORDS] = {0};
	int64		dcount[2] = {0};
	Exec		x = {0};
	AggTake		at = {.cx = CurrentMemoryContext};
	const char *why;

	fresh_shm();
	build_test_plan(&tp, ngran, SIFT_VK_MAXCOLS, true);
	em.amap[0] = 0;
	x.q = &q;
	x.run = &run;
	x.em = &em;
	x.plan = &tp.plan;
	x.conn = &conn;
	x.glo = 0;
	x.ghi = ngran;
	x.cache_limit = (uint64) 192 << 20;
	x.granules_per_job = sift_gpu_conn_shared(x.conn) ? GRANULES_PER_JOB_SHARED : GRANULES_PER_JOB_LOCAL;
	x.keys = palloc0((Size) ngran * SIFT_VK_MAXCOLS * sizeof(SiftVkKey));
	x.resident = palloc0((Size) ngran * SIFT_VK_MAXCOLS);

	/* 2A: COUNT(DISTINCT) across 2048 granules */
	x.dist = true;
	x.main_job = false;
	x.dgroups = 1;
	x.dcount = dcount;
	x.job = (SiftVkJob) {.mode = SIFT_VK_UNGROUPED, .ncols = SIFT_VK_MAXCOLS, .nkeys = 0, .naggs = 0,
		.nops = 1, .ops = ops};
	x.djob = (SiftVkJob) {.mode = SIFT_VK_HASH, .ncols = SIFT_VK_MAXCOLS, .nkeys = 1, .naggs = 0,
		.est_groups = 4096, .finish = SIFT_VK_FIN_COUNT, .nops = 1, .ops = ops};
	SIFT_CHECK(confirm_finish(&x));

	mock_mode = MOCK_WHOLE_JOB;
	mock_seen_ngran = 0;
	why = run_whole(&x, &x.djob, take_distinct, NULL);
	SIFT_CHECK(why == NULL);
	SIFT_CHECK(mock_seen_ngran == ngran);
	SIFT_CHECK(mock_seen_finish == SIFT_VK_FIN_COUNT);
	SIFT_CHECK(mock_req_pages >= 2);
	SIFT_CHECK(dcount[0] == (int64) ngran * 7);

	/* 2B: FIN_TOPK across 2048 granules */
	x.dist = false;
	x.main_job = true;
	x.job = (SiftVkJob) {.mode = SIFT_VK_HASH, .ncols = SIFT_VK_MAXCOLS, .nkeys = 1, .naggs = 1,
		.est_groups = 4096, .finish = SIFT_VK_FIN_TOPK, .topk = {.k = 10, .ncomp = 1},
		.nops = 1, .ops = ops};
	x.job.agg[0] = (SiftVkAgg) {.kind = SIFT_VK_AK_COUNT_STAR, .vreg = SIFT_VK_NONE8, .freg = SIFT_VK_NONE8};
	SIFT_CHECK(confirm_finish(&x));
	SIFT_CHECK(x.job.finish == SIFT_VK_FIN_TOPK);

	folded_records = 0;
	fold_verify_seq = true;
	fold_mismatch = false;
	mock_seen_ngran = 0;
	why = run_whole(&x, &x.job, take_groups, &at);
	mock_mode = MOCK_OFF;
	SIFT_CHECK(why == NULL);
	SIFT_CHECK(mock_seen_ngran == ngran);
	SIFT_CHECK(mock_seen_finish == SIFT_VK_FIN_TOPK);
	SIFT_CHECK(mock_req_pages >= 2);
	SIFT_CHECK(folded_records == 10 && !fold_mismatch);
	free(mock_req_buf);
	mock_req_buf = NULL;
	pgshim_reset();
}

/*
 * Test 3 (H10): result payload > MaxAllocSize (1 GiB) streamed across 4 MiB
 * pages directly into fold_group without non-Huge MemoryContextAlloc abort.
 */
static void
test_result_over_maxalloc_stream_fold(void)
{
	/* 22,500,000 * 48 bytes = 1,080,000,000 bytes > MaxAllocSize (1,073,741,823);
	 * 48 does not divide 4 MiB (4,194,304 % 48 == 16), stressing split records. */
	const uint32 ngroups = 22500000;
	const uint32 rec_words = 6;
	TestPlan	tp;
	SiftAggSpec spec = {.naggs = 1, .nkeys = 1};
	SiftGpuQuery q = {.spec = &spec, .ncols = 1};
	SiftGpuRun	run = {0};
	SiftGpuEmit em = {0};
	SiftGpuConn conn = {.shm = shm, .rcx = CurrentMemoryContext, .caps = {.table_bytes = (uint64) 64 << 20}};
	uint32		ops[SIFT_VK_OP_WORDS] = {0};
	Exec		x = {0};
	AggTake		at = {.cx = CurrentMemoryContext};
	volatile bool threw = false;
	const char *volatile why = NULL;
	size_t		live_before,
				live_after;

	fresh_shm();
	build_test_plan(&tp, 1, 1, false);
	em.amap[0] = 0;
	x.q = &q;
	x.run = &run;
	x.em = &em;
	x.plan = &tp.plan;
	x.conn = &conn;
	x.glo = 0;
	x.ghi = 1;
	x.cache_limit = (uint64) 64 << 20;
	x.granules_per_job = 1024;
	x.keys = palloc0(sizeof(SiftVkKey));
	x.resident = palloc0(1);
	x.job = (SiftVkJob) {.mode = SIFT_VK_HASH, .ncols = 1, .nkeys = 1, .naggs = 1,
		.est_groups = ngroups, .finish = SIFT_VK_FIN_GROUPS, .nops = 1, .ops = ops};
	x.job.agg[0] = (SiftVkAgg) {.kind = SIFT_VK_AK_COUNT_STAR, .vreg = SIFT_VK_NONE8, .freg = SIFT_VK_NONE8};

	folded_records = 0;
	fold_verify_seq = true;
	fold_mismatch = false;
	fold_last_key = -1;
	mock_mode = MOCK_HUGE_STREAM;
	mock_stream_ngroups = ngroups;
	mock_stream_rec_words = rec_words;
	mock_stream_off = 0;
	live_before = pgshim_live_bytes();

	pgshim_error_hook = throw_error;
	PG_TRY();
	{
		why = run_all(&x, &x.job, take_groups, &at);
	}
	PG_CATCH();
	{
		threw = true;
	}
	PG_END_TRY();
	pgshim_error_hook = NULL;
	mock_mode = MOCK_OFF;
	live_after = pgshim_live_bytes();

	SIFT_CHECK(!threw);
	SIFT_CHECK(why == NULL);
	SIFT_CHECK(folded_records == ngroups);
	SIFT_CHECK(!fold_mismatch);
	SIFT_CHECK(fold_last_key == (int64) ngroups - 1);
	SIFT_CHECK(live_after <= live_before + (16u << 20));
	SIFT_CHECK(sift_gpu_slot_state(sift_gpu_slot_read(&shm->slot[0])) == SIFT_GPU_S_FREE);
	pgshim_reset();
}

int
main(void)
{
	MyProcPid = getpid();
	sift_gpu_device = "";
	shm = aligned_alloc(64, TYPEALIGN(64, SIFT_GPU_SHM_BYTES));
	SIFT_CHECK(shm != NULL);
	pgshim_keep();
	if (unit_wants("wire_budget"))
		test_wire_pack_metadata_budget();
	if (unit_wants("large_granules"))
		test_over_1024_granules_distinct_and_topk();
	if (unit_wants("huge_stream"))
		test_result_over_maxalloc_stream_fold();
	free(shm);
	puts("gpu_wire_slot: ok");
	return 0;
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void batch_build(void) { pgshim_unreached("batch_build"); }
void batch_check(void) { pgshim_unreached("batch_check"); }
void free_tabs(void) { pgshim_unreached("free_tabs"); }
void plan_free(void) { pgshim_unreached("plan_free"); }
void plan_job(void) { pgshim_unreached("plan_job"); }
void reap_tabs(void) { pgshim_unreached("reap_tabs"); }
void slot_abandon(void) { pgshim_unreached("slot_abandon"); }
void tab_store(void) { pgshim_unreached("tab_store"); }
void tab_verify(void) { pgshim_unreached("tab_verify"); }
