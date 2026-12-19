/*
 * test/unit/agg/par/rows_dsm_pin.c - unit checks for C5 (rows_fill isnull allocation check on scratch exhaustion),
 * H11 (bounded parallel radix DSM chunk pool cap), and T4-5 (pinrun arenas_fit / sift_agg_pin_wanted & thread clamping).
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "agg/par/dsm.c"
#include "agg/par/pinrun.c"
#include "agg/par/run_rows.c"
#include "agg/par/host.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

int			work_mem = 65536;
double		hash_mem_multiplier = 1.0;

size_t
get_hash_memory_limit(void)
{
	return (size_t) ((double) work_mem * hash_mem_multiplier * 1024.0);
}

/* ---- stubs for run_rows.c / dsm.c / pinrun.c ---- */

static uint64 fake_active[SIFT_PIN_ACTIVE_WORDS];
static int64 fake_i[64];
static bool fake_null[64];
static const char *fake_s[64];
static uint32 fake_slen[64];
static uint32 fake_nact = 64;

bool
sift_agg_key_generic(const SiftAggSpec *spec, const SiftAggCol *c)
{
	return false;
}

Size
sift_par_coord_size_custom(uint32 max_chunks)
{
	return SIFT_PAR_SHM_ALIGN + TYPEALIGN(SIFT_PAR_SHM_ALIGN, sizeof(SiftParCoord)) +
		TYPEALIGN(SIFT_PAR_SHM_ALIGN, sift_morsel_size(1)) + mul_size(SIFT_RADIX_CHUNK_SIZE, max_chunks);
}

const SiftPinSlot *
sift_pin_win_slot(const SiftPinWin *w, uint32 item)
{
	return (const SiftPinSlot *) (uintptr_t) 1;
}

uint32
sift_pin_slot_job(const SiftPinSlot *sl)
{
	return 3;
}

uint64
sift_pin_win_rows(const SiftPinWin *w)
{
	return 100000;
}

bool
par_arena_full(SiftArena *a, SiftErr *err)
{
	sift_err_fill(err, SIFT_ERR_ARENA_FULL, 0, a->cap - a->used, "scratch full");
	return false;
}

bool
par_load(const ParShape *sh, const SiftPinSlot *sl, SiftArena *scratch, SiftErr *err, ParLoad *ld)
{
	static ColView cv[SIFT_PAR_ROWS_MAX_KEYS];

	memset(ld, 0, sizeof(*ld));
	ld->n = fake_nact;
	ld->nact = fake_nact;
	ld->active = fake_active;
	ld->cv = cv;
	for (int i = 0; i < SIFT_PAR_ROWS_MAX_KEYS; i++)
	{
		ld->cv[i].i = fake_i;
		ld->cv[i].isnull = fake_null;
		ld->cv[i].s = fake_s;
		ld->cv[i].slen = fake_slen;
	}
	return true;
}

/* C5: when scratch has room for tid + key[j] but not isnull[j], rows_fill must fail cleanly with SIFT_ERR_ARENA_FULL, never segfault */
static void
test_rows_fill_isnull_scratch_exhaustion(void)
{
	SiftAggParScan scan = {0};
	uint8		buf[4096];
	uint32		full_ok = 0,
				full_err = 0;

	memset(fake_active, 0, sizeof(fake_active));
	fake_active[0] = ~UINT64CONST(0);
	for (int i = 0; i < 64; i++)
	{
		fake_i[i] = i * 13 - 100;
		fake_null[i] = (i % 7) == 0;
		fake_s[i] = "abc";
		fake_slen[i] = 3;
	}

	/* Single integer key: exact boundary where tid (512B) + key[0] (512B) fit, isnull[0] (64B) does NOT */
	scan.sh.rs = (SiftParRowsSpec) {.nkeys = 1,.k = 10};
	scan.sh.rkey_at[0] = 0;
	for (size_t cap = 0; cap <= 2048; cap += 8)
	{
		SiftArena	scratch;
		SiftParRowsBatch out = {0};
		SiftErr		err = {0};
		bool		ok;

		sift_arena_init(&scratch, buf, cap);
		ok = rows_fill(&scan, 0, 0, 1, &scratch, &out, &err);
		if (ok)
		{
			SIFT_CHECK(out.n == 64 && out.tid != NULL && out.key[0] != NULL && out.isnull[0] != NULL);
			SIFT_CHECK(out.key[0][5] == fake_i[5] && out.isnull[0][7] == fake_null[7]);
			full_ok++;
		}
		else
		{
			SIFT_CHECKF(err.code == SIFT_ERR_ARENA_FULL, "cap=%zu err=%d", cap, err.code);
			full_err++;
		}
	}
	SIFT_CHECK(full_ok > 0 && full_err > 0);

	/* Mixed text + int key: str[0] + key[1] fit, isnull[1] fails */
	scan.sh.rs = (SiftParRowsSpec) {.nkeys = 2,.k = 10,.str = {true, false}};
	scan.sh.rkey_at[0] = 0;
	scan.sh.rkey_at[1] = 1;
	for (size_t cap = 0; cap <= 3072; cap += 16)
	{
		SiftArena	scratch;
		SiftParRowsBatch out = {0};
		SiftErr		err = {0};
		bool		ok;

		sift_arena_init(&scratch, buf, cap);
		ok = rows_fill(&scan, 0, 0, 1, &scratch, &out, &err);
		if (ok)
			SIFT_CHECK(out.n == 64 && out.str[0] != NULL && out.key[1] != NULL && out.isnull[1] != NULL);
		else
			SIFT_CHECKF(err.code == SIFT_ERR_ARENA_FULL, "mixed cap=%zu err=%d", cap, err.code);
	}
}

/* H11: DSM chunk pool must stay bounded independently of huge expected_bytes / hash memory limit */
static void
test_dsm_pool_bounded(void)
{
	const double huge = 4.0 * (double) (UINT64CONST(1) << 30);	/* 4 GiB */
	const uint32 radix_chunks = sift_agg_par_chunks(SAGG_P_RADIX_GROUPED, huge);
	const uint32 twostage_chunks = sift_agg_par_chunks(SAGG_P_TWO_STAGE, huge);
	const SiftAggParShape sh = {
		.strategy = SAGG_P_RADIX_GROUPED,
		.nworkers = 4,
		.n_parts = 16,
		.part_ref_bytes = 64,
		.n_children = 1,
		.n_aggs = 2,
		.max_chunks = 65536,	/* 4 GiB raw chunk request */
		.radix_nparts = 64,
		.plain_slot_bytes = 128,
	};
	const Size	dsm_bytes = sift_agg_par_dsm_size(&sh);

	SIFT_CHECKF(radix_chunks <= 1024, "radix chunks=%u exceeds 64 MiB cap (1024)", radix_chunks);
	SIFT_CHECKF(twostage_chunks <= 1024, "two-stage chunks=%u exceeds 64 MiB cap (1024)", twostage_chunks);
	SIFT_CHECKF(dsm_bytes <= ((Size) 64 << 20) + ((Size) 4 << 20), "dsm_bytes=%zu exceeds bounded cap", dsm_bytes);
}

/* T4-5: sift_agg_pin_wanted respects work_mem/arenas_fit and pinrun clamps nthreads instead of dropping to 1 */
static void
test_pin_wanted_and_arenas_fit(void)
{
	SiftAggCol	key = {.attno = 1,.typid = TIMESTAMPTZOID,.src = SAGG_SRC_ATTR};
	SiftAggCall call = {.kind = SAGG_COUNT_STAR};
	const SiftAggSpec spec = {.nkeys = 1,.key = &key,.naggs = 1,.agg = &call,.nbins = 1,.bin = {{.key = 0,.stride_us = 3600000000LL}},.groups_est = 100};
	const int	saved_wm = work_mem;
	const int	saved_w = max_parallel_workers_per_gather;
	SiftAggPinRun r = {0};
	size_t		state = 0,
				sink = 0;

	/* 4 MiB work_mem cannot fit even 2 threads of tseries (2 * 15 MiB = 30 MiB): sift_agg_pin_wanted must be false */
	work_mem = 4096;
	max_parallel_workers_per_gather = 3;
	SIFT_CHECKF(!sift_agg_pin_wanted(&spec), "sift_agg_pin_wanted must return false at 4MB work_mem");

	/* 64 MiB work_mem (48 MiB budget) with 8 pool threads: tseries needs 15 MiB/thread -> fits 3 threads */
	work_mem = 65536;
	max_parallel_workers_per_gather = 7;
	SIFT_CHECKF(sift_agg_pin_wanted(&spec), "sift_agg_pin_wanted must return true at 64MB work_mem (clamped threads)");

	/* Verify arenas_fit holds at 3 threads for tseries (2 MiB scratch) and 2 threads for star (8 MiB scratch) */
	r.d.gs = (SiftParGroupSpec) {.nk = 1,.nsum = 1};
	r.d.scratch_bytes = 2u << 20;
	SIFT_CHECK(arenas_fit(&r, 3, &state, &sink));
	SIFT_CHECK(!arenas_fit(&r, 4, &state, &sink));
	r.d.scratch_bytes = 8u << 20;
	SIFT_CHECK(arenas_fit(&r, 2, &state, &sink));
	SIFT_CHECK(!arenas_fit(&r, 3, &state, &sink));

	work_mem = saved_wm;
	max_parallel_workers_per_gather = saved_w;
}

int
main(void)
{
	pgshim_keep();
	test_rows_fill_isnull_scratch_exhaustion();
	test_dsm_pool_bounded();
	test_pin_wanted_and_arenas_fit();
	par_host_before_shmem_exit();
	par_host_proc_exit();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
int par_add_leaf(ParShape *sh, int leaf, bool codes) { pgshim_unreached("par_add_leaf"); }
bool par_plain_col(const SiftAggCol *c) { pgshim_unreached("par_plain_col"); }
void sift_agg_rows_put_raw(SiftAggRows *r, const int64 *ival, const char *const *str, const uint32 *slen, const bool *isnull, uint64 tid) { pgshim_unreached("sift_agg_rows_put_raw"); }
SiftParRows * sift_par_rows_create(SiftParArenas *ar, const SiftParRowsSpec *spec, const SiftParRowsHooks *hooks, SiftErr *err) { pgshim_unreached("sift_par_rows_create"); }
bool sift_par_rows_excludes(const SiftParRows *r, int64 min, int64 max, bool has_null) { pgshim_unreached("sift_par_rows_excludes"); }
bool sift_pin_win_feed(SiftPinWin *w, uint32 item, uint32 job) { pgshim_unreached("sift_pin_win_feed"); }
bool sift_pin_win_job_zone(const SiftPinWin *w, uint32 job, int64 *min, int64 *max, bool *has_null) { pgshim_unreached("sift_pin_win_job_zone"); }
void sift_pin_win_release(SiftPinWin *w, uint32 item) { pgshim_unreached("sift_pin_win_release"); }
void sift_pin_win_serial_head(SiftPinWin *w, uint32 n) { pgshim_unreached("sift_pin_win_serial_head"); }
uint64 sift_pin_win_tid(SiftPinWin *w, uint32 job, uint32 row) { pgshim_unreached("sift_pin_win_tid"); }
void sift_pin_win_track_zone(SiftPinWin *w, int leaf) { pgshim_unreached("sift_pin_win_track_zone"); }
