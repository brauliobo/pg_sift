/*
 * test/unit/col/f2/build_regress.c - Track F1 unit regressions:
 *   - T-P0-1: sift_preagg_v2_finish_ng() when actual_ng > the capacity (and sift_preagg_v2_grow())
 *   - T-P0-4: sift_fsm_alloc_bulk_extent() lock ordering (Block 0, then the extension lock, as core/extlock.h orders them; the catalog lookups of the
 *             extension lock before Block 0) and InvalidBuffer guard after sift_extend_zeroed_to()
 *   - T-P0-5: float8 NaN strict weak ordering in stage_cursor.c loser tree & rowbuf/sort.c
 *   - T-P1-1 / T-P1-4: bulk-extent eligibility & sift_bulk_run_abort() secondary error handling
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include <math.h>

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "col/f2/build/stage_int.h"
#include "col/f2/build/stream_int.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/extlock.h"
#include "core/f2/bulk_run.h"
#include "core/f2/fsm/int.h"
#include "core/limits.h"
#include "storage/bulk_write.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];
SiftF2StageStats *sift_f2_stage_stats_cur = NULL;

/* ---- Mock storage/lock/FSM harness for bulk_run.c ---- */
volatile uint32 InterruptHoldoffCount;
static bool mock_file_is_new = true;
static bool mock_block0_held = false;
static bool mock_ext_held = false;
static bool mock_ext_lock_under_b0 = false;
static bool mock_prepared = false;
static bool mock_prepare_under_b0 = false;
static bool mock_extend_under_b0 = false;
static bool mock_invalid_buf_unlocked = false;
static bool mock_extend_returns_invalid = false;
static bool mock_bulk_finish_throws = false;
static int	mock_bulk_start_calls = 0;
static int	mock_fsm_alloc_calls = 0;
static BlockNumber mock_hw = 10;
static BlockNumber mock_eof = 10;
static SMgrRelationData mock_smgr;
static FormData_pg_class mock_pg_class;
static RelationData mock_rel = {.rd_rel = &mock_pg_class,.rd_smgr = &mock_smgr};

sigjmp_buf *PG_exception_stack = NULL;
ErrorContextCallback *error_context_stack = NULL;

static void
pg_try_error_hook(void)
{
	if (PG_exception_stack != NULL)
		siglongjmp(*PG_exception_stack, 1);
}

void
FlushErrorState(void)
{
}

void
sift_fsm_high_water_check(Relation rel, BlockNumber start, uint32 n)
{
}

void
pg_re_throw(void)
{
	if (PG_exception_stack != NULL)
		siglongjmp(*PG_exception_stack, 1);
	ereport(ERROR, (errmsg("pg_re_throw")));
}

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return parent;
}

bool
sift_maint_file_is_new(Relation rel)
{
	return mock_file_is_new;
}

FsmCtx
sift_fsm_ctx_open(Relation rel)
{
	SIFT_CHECK(!mock_block0_held && mock_prepared);
	mock_block0_held = true;
	return (FsmCtx) {.rel = rel,.buf0 = 1};
}

void
sift_fsm_ctx_close(FsmCtx *c)
{
	SIFT_CHECK(mock_block0_held);
	SIFT_CHECK(BufferIsValid(c->buf0));
	mock_block0_held = false;
	c->buf0 = InvalidBuffer;
}

BlockNumber
sift_fsm_high_water(FsmCtx *c)
{
	SIFT_CHECK(mock_block0_held);
	return mock_hw;
}

void
sift_fsm_set_high_water(FsmCtx *c, SiftXlog *x, BlockNumber high_water)
{
	SIFT_CHECK(mock_block0_held);
	mock_hw = high_water;
}

void
sift_extension_prepare(Relation rel)
{
	if (mock_block0_held)
		mock_prepare_under_b0 = true;
	mock_prepared = true;
}

void
sift_extension_release(Relation rel)
{
	mock_ext_held = false;
	mock_prepared = false;
}

void
sift_extension_lock(Relation rel)
{
	if (mock_block0_held)
		mock_ext_lock_under_b0 = true;
	mock_ext_held = true;
}

bool
sift_extension_any_held(void)
{
	return mock_ext_held;
}

void
sift_extension_unlock(Relation rel)
{
	SIFT_CHECK(mock_ext_held);
	mock_ext_held = false;
}

Buffer
sift_extend_zeroed_to(Relation rel, BlockNumber nblocks)
{
	if (mock_block0_held)
		mock_extend_under_b0 = true;
	if (mock_eof < nblocks)
		mock_eof = nblocks;
	if (mock_extend_returns_invalid)
		return InvalidBuffer;
	return 2;
}

void
UnlockReleaseBuffer(Buffer buffer)
{
	if (!BufferIsValid(buffer))
		mock_invalid_buf_unlocked = true;
}

BlockNumber
sift_extend_zeroed_locked_to(Relation rel, BlockNumber eof, BlockNumber nblocks)
{
	SIFT_CHECK(mock_ext_held);
	if (mock_block0_held)
		mock_extend_under_b0 = true;
	if (mock_eof < nblocks)
		mock_eof = nblocks;
	return mock_eof;
}

BlockNumber
smgrnblocks(SMgrRelation reln, ForkNumber forknum)
{
	return mock_eof;
}

void
smgrzeroextend(SMgrRelation reln, ForkNumber forknum, BlockNumber blocknum, int nblocks, bool skipFsync)
{
	SIFT_CHECK(mock_ext_held);
	if (blocknum + (BlockNumber) nblocks > mock_eof)
		mock_eof = blocknum + (BlockNumber) nblocks;
}

void
sift_test_check_disk_full(BlockNumber nblocks)
{
}

GenericXLogState *
GenericXLogStart(Relation relation)
{
	static int	dummy_xlog;

	return (GenericXLogState *) &dummy_xlog;
}

XLogRecPtr
GenericXLogFinish(GenericXLogState *state)
{
	return 1;
}

SiftExtent
sift_fsm_alloc(Relation rel, uint32 nblocks)
{
	mock_fsm_alloc_calls++;
	return (SiftExtent) {.start = mock_hw,.nblocks = nblocks};
}

BulkWriteState *
smgr_bulk_start_rel(Relation rel, ForkNumber forknum)
{
	mock_bulk_start_calls++;
	return (BulkWriteState *) &mock_smgr;
}

void
smgr_bulk_finish(BulkWriteState *bulkstate)
{
	if (mock_bulk_finish_throws)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("simulated smgr_bulk_finish error")));
}

void
smgr_bulk_write(BulkWriteState *bulkstate, BlockNumber blocknum, BulkWriteBuffer buf, bool page_std)
{
}

BulkWriteBuffer
smgr_bulk_get_buf(BulkWriteState *bulkstate)
{
	static PGIOAlignedBlock blk;

	return &blk;
}

/* ---- T-P0-1: sift_preagg_v2_finish_ng when actual_ng > the capacity ---- */
static void
test_p0_1_shrink_preagg_overflow(void)
{
	SiftPreaggPlan plan = {0};
	SiftPreaggBuild *pa;
	int64		dim_v[4] = {10, 20, 10, 30};
	int64		meas_v[4] = {1, 2, 3, 4};
	SiftColIn	cols[2] = {
		{.kind = SIFT_CELL_INT,.i = dim_v},
		{.kind = SIFT_CELL_INT,.i = meas_v}
	};
	void	   *sec;
	uint64		sec_len = 0;
	const SiftPreaggSecHdr *hdr;
	const SiftPreaggCubeDesc *cd;
	const uint32 *first;
	uint32		ncells;

	plan.ncubes = 1;
	plan.ncols = 2;
	plan.exempt = 1;
	plan.cube[0].ndims = 1;
	plan.cube[0].nmeasures = 1;
	plan.cube[0].dim_leaf[0] = 0;
	plan.cube[0].dim_kind[0] = SIFT_PDIM_INT64;
	plan.cube[0].meas_leaf[0] = 1;
	plan.cube[0].meas_kind[0] = SIFT_PMEAS_INT64;
	plan.cube[0].max_groups_per_gran = 64;

	pa = sift_preagg_v2_begin(&plan, 4, NULL);
	for (uint32 g = 0; g < 4; g++)
		SIFT_CHECK(sift_preagg_v2_add_granule(pa, g, cols, 4, NULL, 4096));

	/* actual_ng (20) > pa_cap (4): must pad tail safely without reading past first[k] into cells[k] */
	sec = sift_preagg_v2_finish_ng(pa, 20, &sec_len);
	SIFT_CHECK(sec != NULL && sec_len > sizeof(SiftPreaggSecHdr));
	hdr = (const SiftPreaggSecHdr *) sec;
	SIFT_CHECK(hdr->magic == SIFT_PREAGG_MAGIC && hdr->ngranules == 20 && hdr->ncubes == 1);
	cd = (const SiftPreaggCubeDesc *) ((const char *) sec + hdr->cubes_off);
	first = (const uint32 *) ((const char *) sec + cd[0].gran_dir_off);
	ncells = 0;
	for (uint32 g = 0; g < 4; g++)
	{
		void	   *cells = NULL;
		uint32		gc = 0;

		SIFT_CHECK(sift_preagg_gran_unpack(&cd[0], (const char *) sec + cd[0].cells_off + first[g], first[g + 1] - first[g], &cells, &gc));
		ncells += gc;
		if (cells != NULL)
			pfree(cells);
	}
	SIFT_CHECKF(ncells == 12, "expected 12 cells across 4 granules, got %u", ncells);
	for (uint32 g = 4; g <= 20; g++)
		SIFT_CHECKF(first[g] == first[4], "padded first[%u] = %u != %u (heap over-read into cells)", g, first[g], first[4]);
	pfree(sec);

	/* Also verify sift_preagg_v2_grow() retains 100% granule coverage past initial pa_cap */
	pa = sift_preagg_v2_begin(&plan, 4, NULL);
	for (uint32 g = 0; g < 4; g++)
		SIFT_CHECK(sift_preagg_v2_add_granule(pa, g, cols, 4, NULL, 4096));
	sift_preagg_v2_grow(pa, 16);
	for (uint32 g = 4; g < 12; g++)
		SIFT_CHECK(sift_preagg_v2_add_granule(pa, g, cols, 4, NULL, 4096));
	sec = sift_preagg_v2_finish_ng(pa, 12, &sec_len);
	SIFT_CHECK(sec != NULL && sec_len > sizeof(SiftPreaggSecHdr));
	hdr = (const SiftPreaggSecHdr *) sec;
	SIFT_CHECK(hdr->magic == SIFT_PREAGG_MAGIC && hdr->ngranules == 12 && hdr->ncubes == 1);
	cd = (const SiftPreaggCubeDesc *) ((const char *) sec + hdr->cubes_off);
	first = (const uint32 *) ((const char *) sec + cd[0].gran_dir_off);
	ncells = 0;
	for (uint32 g = 0; g < 12; g++)
	{
		void	   *cells = NULL;
		uint32		gc = 0;

		SIFT_CHECK(sift_preagg_gran_unpack(&cd[0], (const char *) sec + cd[0].cells_off + first[g], first[g + 1] - first[g], &cells, &gc));
		SIFT_CHECKF(gc == 3, "granule %u missing preagg cells after grow (got %u)", g, gc);
		ncells += gc;
		if (cells != NULL)
			pfree(cells);
	}
	SIFT_CHECKF(ncells == 36, "expected 36 cells across 12 grown granules, got %u", ncells);
	pfree(sec);
}

/* ---- A5-P0-6: the per-fact mean of floats whose sum leaves the range of a double stays their mean ---- */
static void
test_per_fact_float_sum_overflow(void)
{
	SiftPreaggPlan plan = {.ncubes = 1,.ncols = 3,.exempt = 1};
	int64		len_v[1] = {3};
	uint32		eoff[2] = {0, 3};
	int64		dim_v[3] = {7, 7, 7};
	double		elem_v[3] = {1.5e308, 1.5e308, 1.5e308};
	SiftColIn	cols[3] = {{.kind = SIFT_CELL_INT,.i = len_v,.hint = SIFT_CHINT_LIST,.eoff = eoff},
						   {.kind = SIFT_CELL_INT,.i = dim_v,.group1 = 1},
						   {.kind = SIFT_CELL_F8,.f = elem_v,.group1 = 1}};
	SiftPreaggBuild *pa;
	void	   *sec;
	uint64		sec_len = 0;
	const SiftPreaggSecHdr *hdr;
	const SiftPreaggCubeDesc *cd;
	const SiftPreaggMeasure *fm;

	plan.cube[0] = (SiftPreaggCubeDesc) {.ndims = 1,.nmeasures = 1,.flags = SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT,.max_groups_per_gran = 64};
	plan.cube[0].dim_leaf[0] = 1;
	plan.cube[0].dim_kind[0] = SIFT_PDIM_INT64;
	plan.cube[0].meas_leaf[0] = 2;
	plan.cube[0].meas_kind[0] = SIFT_PMEAS_F8;
	pa = sift_preagg_v2_begin(&plan, 1, NULL);
	SIFT_CHECK(sift_preagg_v2_add_granule(pa, 0, cols, 1, NULL, 4096));
	sec = sift_preagg_v2_finish_ng(pa, 1, &sec_len);
	SIFT_CHECK(sec != NULL);
	const uint32 *pf;
	void	   *cells = NULL;
	uint32		nc = 0;

	hdr = (const SiftPreaggSecHdr *) sec;
	cd = (const SiftPreaggCubeDesc *) ((const char *) sec + hdr->cubes_off);
	pf = (const uint32 *) ((const char *) sec + cd->gran_dir_off);
	SIFT_CHECK(sift_preagg_gran_unpack(cd, (const char *) sec + cd->cells_off + pf[0], pf[1] - pf[0], &cells, &nc) && nc == 1);
	fm = sift_pag_fact_meas(cd, sift_pag_group(cd, cells, 0), 0);
	SIFT_CHECKF(!(fm->flags & SIFT_PM_HAS_NAN) && fm->u.f.sum_hi + fm->u.f.sum_lo == 1.5e308,
				"the mean of [1.5e308 x3] is 1.5e308: flags %x sum %g + %g", fm->flags, fm->u.f.sum_hi, fm->u.f.sum_lo);
	pfree(cells);
	pfree(sec);
}

/* ---- T-P0-4: bulk_run lock hierarchy & InvalidBuffer guard ---- */
static void
test_p0_4_bulk_run_locks_and_invalid_buf(void)
{
	SiftExtent	ext = {0};
	SiftBulkRun *run = NULL;

	mock_file_is_new = true;
	mock_block0_held = false;
	mock_ext_held = false;
	mock_ext_lock_under_b0 = false;
	mock_prepare_under_b0 = false;
	mock_extend_under_b0 = false;
	mock_invalid_buf_unlocked = false;
	mock_extend_returns_invalid = true;
	mock_hw = 20;
	mock_eof = 10;				/* forces eof < hw path -> sift_extend_zeroed_to returning InvalidBuffer */

	sift_fsm_alloc_bulk_extent(&mock_rel, 16, &ext, &run);
	SIFT_CHECKF(mock_ext_lock_under_b0 && mock_extend_under_b0, "the extension lock is taken after Block 0 and the file extended under both (core/extlock.h)");
	SIFT_CHECKF(!mock_prepare_under_b0, "the catalog lookups of the extension lock ran under Block 0");
	SIFT_CHECKF(!mock_invalid_buf_unlocked, "UnlockReleaseBuffer called with InvalidBuffer");
	SIFT_CHECK(!mock_block0_held && !mock_ext_held);
	SIFT_CHECK(ext.start == 20 && ext.nblocks == 16 && mock_hw == 36 && run != NULL);
	if (run != NULL)
		sift_bulk_run_end(run);

	/* T-P1-1: CIC (!file_is_new) bulk-extends without smgr_bulk_write; parallel worker (bulk_building_relid) enables smgr_bulk_write */
	{
		Oid			prev;

		mock_file_is_new = false;
		SIFT_CHECK(!sift_bulk_run_eligible(&mock_rel));
		mock_hw = 36;
		mock_eof = 36;
		run = NULL;
		sift_fsm_alloc_bulk_extent(&mock_rel, 8, &ext, &run);
		SIFT_CHECK(ext.start == 36 && ext.nblocks == 8 && mock_hw == 44 && run == NULL);

		prev = sift_bulk_run_set_building(RelationGetRelid(&mock_rel));
		SIFT_CHECK(sift_bulk_run_eligible(&mock_rel));
		run = NULL;
		sift_fsm_alloc_bulk_extent(&mock_rel, 8, &ext, &run);
		SIFT_CHECK(ext.start == 44 && ext.nblocks == 8 && mock_hw == 52 && run != NULL);
		if (run != NULL)
			sift_bulk_run_end(run);
		sift_bulk_run_set_building(prev);
		SIFT_CHECK(!sift_bulk_run_eligible(&mock_rel));
	}
}

/* ---- T-P0-5: float8 NaN strict weak ordering in loser tree & rowbuf_sort ---- */
static void
test_p0_5_float8_nan_order(void)
{
	SiftCellKind kinds[1] = {SIFT_CELL_F8};
	uint16		sort_cols[1] = {0};
	SiftPartSpec spec = {.ncols = 1,.kinds = kinds,.nsort = 1,.sort_cols = sort_cols};
	double		vals_a[5] = {-INFINITY, -1.0, 0.0, INFINITY, NAN};
	double		vals_b[5] = {-2.0, -0.0, 1.0, NAN, NAN};
	bool		nulls_b[5] = {false, false, false, false, true};
	uint64		tids_a[5] = {1, 2, 3, 4, 5};
	uint64		tids_b[5] = {10, 11, 12, 13, 14};
	uint8		keys_a[5][SIFT_BOUND_BYTES] = {{0}};
	uint8		keys_b[5][SIFT_BOUND_BYTES] = {{0}};
	StageColView view_a = {.f = vals_a};
	StageColView view_b = {.f = vals_b,.isnull = nulls_b};
	StageSliceCursor cur_a = {
		.spec = &spec,.chunk_nrows = 5,.row = 0,.tid = tids_a,
		.keys = (const uint8 (*)[SIFT_BOUND_BYTES]) keys_a,.cols = &view_a
	};
	StageSliceCursor cur_b = {
		.spec = &spec,.chunk_nrows = 5,.row = 0,.tid = tids_b,
		.keys = (const uint8 (*)[SIFT_BOUND_BYTES]) keys_b,.cols = &view_b
	};
	int			c_nan_fin,
				c_fin_nan,
				c_nan_inf,
				c_nan_nan;

	/* Compare NaN vs finite and +Inf via sift_f2_stage_cursor_cmp_tail */
	cur_a.row = 4;				/* NaN */
	cur_b.row = 0;				/* -2.0 */
	c_nan_fin = sift_f2_stage_cursor_cmp_tail(&cur_a, &cur_b, false);
	c_fin_nan = sift_f2_stage_cursor_cmp_tail(&cur_b, &cur_a, false);
	SIFT_CHECKF(c_nan_fin > 0 && c_fin_nan < 0, "NaN must order after finite float8 (got %d, %d)", c_nan_fin, c_fin_nan);

	cur_a.row = 3;				/* +Inf */
	cur_b.row = 3;				/* NaN */
	c_nan_inf = sift_f2_stage_cursor_cmp_tail(&cur_b, &cur_a, false);
	SIFT_CHECKF(c_nan_inf > 0, "NaN must order after +Infinity (got %d)", c_nan_inf);

	cur_a.row = 4;				/* NaN, tid 5 */
	cur_b.row = 3;				/* NaN, tid 13 */
	c_nan_nan = sift_f2_stage_cursor_cmp_tail(&cur_a, &cur_b, false);
	SIFT_CHECKF(c_nan_nan < 0, "NaN vs NaN must tie-break on tid (got %d)", c_nan_nan);

	/* Also verify sift_rowbuf_cmp_val orders NaN > +Inf > finite */
	{
		double		rf[4] = {-INFINITY, 1.0, INFINITY, NAN};
		double	   *fcols[1] = {rf};
		SiftRowBuf	rb = {.ncols = 1,.kinds = kinds,.f = fcols};

		SIFT_CHECKF(sift_rowbuf_cmp_val(&rb, 0, 3, 1) > 0, "rowbuf_cmp_val: NaN must be > 1.0");
		SIFT_CHECKF(sift_rowbuf_cmp_val(&rb, 0, 1, 3) < 0, "rowbuf_cmp_val: 1.0 must be < NaN");
		SIFT_CHECKF(sift_rowbuf_cmp_val(&rb, 0, 3, 2) > 0, "rowbuf_cmp_val: NaN must be > +Inf");
		SIFT_CHECKF(sift_rowbuf_cmp_val(&rb, 0, 3, 3) == 0, "rowbuf_cmp_val: NaN == NaN");
	}
}

/* ---- T-P1-4: sift_bulk_run_abort suppresses secondary smgr_bulk_finish error ---- */
static void
abort_bulk_run_cb(void *arg)
{
	SiftBulkRun *run = arg;

	sift_bulk_run_abort(run);
}

static void
test_p1_4_bulk_run_abort_safe(void)
{
	SiftExtent	ext = {.start = 10,.nblocks = 4};
	SiftBulkRun *run;

	mock_file_is_new = true;
	mock_bulk_finish_throws = false;
	run = sift_bulk_run_start_fresh(&mock_rel, &ext, 1);
	SIFT_CHECK(run != NULL);
	sift_bulk_run_write(run, 10, sift_bulk_run_page(run));
	mock_bulk_finish_throws = true;
	SIFT_CHECKF(pgshim_try(abort_bulk_run_cb, run), "sift_bulk_run_abort leaked secondary smgr_bulk_finish error: %s", pgshim_errmsg);
	mock_bulk_finish_throws = false;
}

/* Aggregate safety caps on preagg v2 and skip_index build/join footprint. */
static void
test_preagg_and_skip_agg_caps(void)
{
	SiftPreaggBudget b = {.data = UINT64_C(100) << 30, .slack = SIFT_PAG_BUDGET_SLACK};

	/* Implicit cube: bounded at SIFT_PAG_AGG_CAP (64 MiB) even with 100 GiB base data */
	b.used[0] = SIFT_PAG_AGG_CAP - 1024;
	b.used[1] = 0;
	SIFT_CHECK(sift_preagg_v2_fits(&b, false, 1024));
	SIFT_CHECK(!sift_preagg_v2_fits(&b, false, 1025));

	/* Declared/exempt cube: fits up to min(50% data, SIFT_PAG_AGG_CAP) = 64 MiB */
	b.used_exempt = SIFT_PAG_AGG_CAP - 1024;
	SIFT_CHECK(sift_preagg_v2_exempt_fits(&b, 1024));
	SIFT_CHECK(!sift_preagg_v2_exempt_fits(&b, 1025));

	/* Small table declared preagg uses 4 MiB slack floor rather than 0 */
	b.data        = 4096;
	b.used_exempt = SIFT_PAG_EXPLICIT_SLACK - 64;
	SIFT_CHECK(sift_preagg_v2_exempt_fits(&b, 64));
	SIFT_CHECK(!sift_preagg_v2_exempt_fits(&b, 65));

	/* Skip aggregate ceiling matches 64 MiB cap */
	SIFT_CHECK(SIFT_AUX_SKIP_AGG_CAP == (UINT64_C(64) << 20));
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_preagg_off_max] = SIFT_PREAGG_MAX_OFF;
	strlcpy(mock_pg_class.relname.data, "build_regress_idx", NAMEDATALEN);
	mock_rel.rd_id = 12345;
	pgshim_error_hook = pg_try_error_hook;
	pgshim_keep();

	test_p0_1_shrink_preagg_overflow();
	test_per_fact_float_sum_overflow();
	test_p0_4_bulk_run_locks_and_invalid_buf();
	test_p0_5_float8_nan_order();
	test_p1_4_bulk_run_abort_safe();
	test_preagg_and_skip_agg_caps();

	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_dsm_try(void) { pgshim_unreached("sift_dsm_try"); }
Buffer sift_fsm_share_root(Relation rel) { pgshim_unreached("sift_fsm_share_root"); }

bool
sift_fsm_alloc_reused_locked(FsmCtx *c, uint32 want_blocks, SiftExtent *out)
{
	(void) c;
	(void) want_blocks;
	(void) out;
	return false;
}
bool sift_shm_is_exiting(void) { pgshim_unreached("sift_shm_is_exiting"); }

void sift_cache_delete_context(MemoryContext cx) { MemoryContextDelete(cx); }
