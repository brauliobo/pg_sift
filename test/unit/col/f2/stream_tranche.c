#include "postgres.h"

#include <time.h>

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "access/tableam.h"
#include "storage/lwlock.h"
#include "storage/shmem.h"
#include "utils/guc.h"

#include "core/shm/dsmreg.h"
#include "col/f2/build/int.h"
#include "col/f2/build/par.h"
#include "col/f2/build/stage_int.h"
#include "col/f2/build/stream_int.h"
#include "col/f2/key/marks.h"
#include "col/f2/marks.h"
#include "core/f2/bulk_run.h"
#include "core/limits.h"
#include "core/parbuild.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

/* Include static helpers directly so tests compile identically before and after fixes. */
#include "core/shm/dsmreg.c"
#include "col/f2/build/build.c"
#include "col/f2/order.c"
#include "col/f2/build/stage_merge.c"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];
int			temp_file_limit = -1;
bool		sift_test_build_gate = false;
int			sift_test_col_workers = 0;
Oid			sift_col_building = InvalidOid;
int			ParallelWorkerNumber = -1;
SiftF2StageStats *sift_f2_stage_stats_cur = NULL;
MemoryContext TopMemoryContext = (MemoryContext) 1;
ResourceOwner CurrentResourceOwner = NULL;
volatile uint32 InterruptHoldoffCount = 0;
BackendType MyBackendType = B_BACKEND;
static LWLockPadded mock_main_lwlocks[64];
LWLockPadded *MainLWLockArray = mock_main_lwlocks;

sigjmp_buf *PG_exception_stack = NULL;
ErrorContextCallback *error_context_stack = NULL;

Size
add_size(Size s1, Size s2)
{
	return s1 + s2;
}

void *
repalloc0(void *pointer, Size oldsize, Size size)
{
	void	   *p = repalloc(pointer, size);

	if (size > oldsize)
		memset((char *) p + oldsize, 0, size - oldsize);
	return p;
}
MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return parent;
}

Size
MemoryContextMemAllocated(MemoryContext context, bool recurse)
{
	return 0;
}

void
sift_mem_release_os(Size bytes)
{
}

int
sift_mem_maint_kb(void)
{
	return 1024 * 1024;			/* 1 GiB */
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return (Size) 256 << 20;
}

void
FlushErrorState(void)
{
}

void
pg_re_throw(void)
{
	ereport(ERROR, (errmsg("pg_re_throw")));
}

void
appendStringInfoSpaces(StringInfo str, int count)
{
	while (count-- > 0)
		appendStringInfoChar(str, ' ');
}

typedef struct MockShmemEntry
{
	char		name[64];
	char		buf[64];
} MockShmemEntry;

static MockShmemEntry mock_shmem[16];
static int	mock_shmem_n = 0;
static int	mock_new_tranche_calls = 0;
static int	mock_register_tranche_calls = 0;
static int	mock_dsa_tranche_seen[320];
static int	mock_dsa_create_calls = 0;

void *
ShmemInitStruct(const char *name, Size size, bool *foundPtr)
{
	for (int i = 0; i < mock_shmem_n; i++)
	{
		if (strcmp(mock_shmem[i].name, name) == 0)
		{
			*foundPtr = true;
			return mock_shmem[i].buf;
		}
	}
	SIFT_CHECK(mock_shmem_n < 16 && size <= sizeof(mock_shmem[0].buf));
	strlcpy(mock_shmem[mock_shmem_n].name, name, sizeof(mock_shmem[0].name));
	memset(mock_shmem[mock_shmem_n].buf, 0, sizeof(mock_shmem[0].buf));
	*foundPtr = false;
	return mock_shmem[mock_shmem_n++].buf;
}

bool
LWLockAcquire(LWLock *lock, LWLockMode mode)
{
	return true;
}

void
LWLockRelease(LWLock *lock)
{
}

#if PG_VERSION_NUM >= 190000
int
LWLockNewTrancheId(const char *name)
{
	return 100 + (++mock_new_tranche_calls);
}
#else
int
LWLockNewTrancheId(void)
{
	return 100 + (++mock_new_tranche_calls);
}

void
LWLockRegisterTranche(int tranche_id, const char *tranche_name)
{
	mock_register_tranche_calls++;
}
#endif

static SiftParLeader mock_par_ldr;
static ParallelContext mock_pcxt;
static char mock_shared_buf[131072];
static char mock_parts_buf[8192];
static uint64 mock_next_gen_val = 1;

SiftParLeader *
sift_par_enter(bool concurrent)
{
	memset(&mock_par_ldr, 0, sizeof(mock_par_ldr));
	memset(&mock_pcxt, 0, sizeof(mock_pcxt));
	mock_par_ldr.pcxt = &mock_pcxt;
	return &mock_par_ldr;
}

bool
sift_par_setup(SiftParLeader *ldr, const char *fn, int nworkers, Size shared_size, Size parts_size, Snapshot snapshot)
{
	SIFT_CHECK(shared_size <= sizeof(mock_shared_buf));
	SIFT_CHECK(parts_size <= sizeof(mock_parts_buf));
	ldr->shared = mock_shared_buf;
	ldr->parts = mock_parts_buf;
	return true;
}

bool
sift_par_launch(SiftParLeader *ldr, const char *label, Relation index, int nworkers, SiftParMember *phase)
{
	return false;				/* stop cleanly right after dsa_create_in_place_ext */
}

void
sift_par_end(SiftParLeader *ldr)
{
}

bool
sift_bulk_run_file_private(Relation rel)
{
	return false;
}

Size
dsa_minimum_size(void)
{
	return 4096;
}

dsa_area *
dsa_create_in_place_ext(void *place, size_t size, int tranche_id, dsm_segment *segment, size_t init_segment_size, size_t max_segment_size)
{
	if (mock_dsa_create_calls < (int) lengthof(mock_dsa_tranche_seen))
		mock_dsa_tranche_seen[mock_dsa_create_calls] = tranche_id;
	mock_dsa_create_calls++;
	return (dsa_area *) place;
}

void
dsa_detach(dsa_area *area)
{
}

void
SharedFileSetInit(SharedFileSet *fileset, dsm_segment *seg)
{
	memset(fileset, 0, sizeof(*fileset));
}

void
sift_par_barrier_init(SiftParBarrier *b)
{
	memset(b, 0, sizeof(*b));
}

void
sift_par_barrier_join(SiftParMember *m, SiftParBarrier *b, ParallelContext *pcxt)
{
	*m = (SiftParMember) {.b = b,.pcxt = pcxt,.joined = true};
}

int
NewGUCNestLevel(void)
{
	return 1;
}

int
set_config_option(const char *name, const char *value, GucContext context, GucSource source, GucAction action, bool changeVal, int elevel, bool is_reload)
{
	return 1;
}

void
AtEOXact_GUC(bool isCommit, int nestLevel)
{
}

uint64
sift_manifest_new_gen(Relation rel, uint32 n)
{
	uint64		g = mock_next_gen_val;

	mock_next_gen_val += (uint64) n;
	return g;
}

void
sift_f2_build_fuse_begin(SiftF2Build *bs)
{
}

void
sift_f2_build_fuse_end(SiftF2Build *bs, bool leader, bool concurrent)
{
}

void
sift_f2_build_drop(SiftF2Build *bs, bool unwind)
{
	Assert(bs->fuse == NULL && bs->stage == NULL);
}

static char *mock_stream_captured = NULL;
static uint64 mock_stream_captured_len = 0;
static uint64 mock_stream_captured_cap = 0;
static uint64 mock_stream_pages_emitted = 0;
static const SiftPartStreamWriter *mock_stream_w = NULL;
static uint64 mock_stream_len_changes = 0;
static uint64 mock_stream_last_len = 0;
static PGIOAlignedBlock mock_bulk_pg;

void
sift_fsm_alloc_bulk_extent(Relation rel, uint32 want, SiftExtent *ext_out, SiftBulkRun **run_out)
{
	static BlockNumber next_blk = 100;
	static int	dummy_run;

	ext_out->start = next_blk;
	ext_out->nblocks = want;
	next_blk += want;
	*run_out = (SiftBulkRun *) &dummy_run;
}

Page
sift_bulk_run_page(SiftBulkRun *run)
{
	return mock_bulk_pg.data;
}

void
sift_bulk_run_write(SiftBulkRun *run, BlockNumber blk, Page pg)
{
	uint32		used = SiftPageGetUsed(pg);

	if (mock_stream_w != NULL)
	{
		if (mock_stream_pages_emitted > 0 && mock_stream_w->stream_buf.len != mock_stream_last_len)
			mock_stream_len_changes++;
		mock_stream_last_len = mock_stream_w->stream_buf.len;
	}
	if (mock_stream_captured_len + used > mock_stream_captured_cap)
	{
		mock_stream_captured_cap = Max(mock_stream_captured_cap * 2, mock_stream_captured_len + used + 65536);
		mock_stream_captured = mock_stream_captured
			? realloc(mock_stream_captured, mock_stream_captured_cap)
			: malloc(mock_stream_captured_cap);
	}
	memcpy(mock_stream_captured + mock_stream_captured_len, SiftPageGetData(pg), used);
	mock_stream_captured_len += used;
	mock_stream_pages_emitted++;
}

void
sift_bulk_run_end(SiftBulkRun *run)
{
}

void
sift_page_init_part(Page pg, SiftPageType page_type, uint64 part_gen, uint32 part_id)
{
	memset(pg, 0, BLCKSZ);
	((PageHeader) pg)->pd_lower = SizeOfPageHeaderData;
	((PageHeader) pg)->pd_upper = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
	((PageHeader) pg)->pd_special = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
}

#define MOCK_DSA_SLOTS 64
static void *mock_dsa_ptrs[MOCK_DSA_SLOTS];
static int	mock_dsa_n = 0;

dsa_pointer
dsa_allocate_extended(dsa_area *area, size_t size, int flags)
{
	void	   *p;

	SIFT_CHECK(mock_dsa_n < MOCK_DSA_SLOTS);
	p = malloc(size);
	SIFT_CHECK(p != NULL);
	mock_dsa_ptrs[mock_dsa_n] = p;
	return (dsa_pointer) (++mock_dsa_n);
}

void *
dsa_get_address(dsa_area *area, dsa_pointer dp)
{
	SIFT_CHECK(dp >= 1 && dp <= (dsa_pointer) mock_dsa_n);
	return mock_dsa_ptrs[dp - 1];
}

void
dsa_free(dsa_area *area, dsa_pointer dp)
{
}

static void
mock_dsa_reset(void)
{
	for (int i = 0; i < mock_dsa_n; i++)
	{
		free(mock_dsa_ptrs[i]);
		mock_dsa_ptrs[i] = NULL;
	}
	mock_dsa_n = 0;
}

static BlockNumber mock_heap_pages = 0;
static double mock_heap_tuples = 0.0;
static int	mock_sample_rows_seen = 0;
static int	mock_manifest_splits = 0;
static double mock_sample_comp_bpr = 100.0;
static SiftColRel mock_col_rel;

Size
table_parallelscan_estimate(Relation rel, Snapshot snapshot)
{
	return 64;
}
void
table_parallelscan_initialize(Relation rel, ParallelTableScanDesc pscan, Snapshot snapshot)
{
}
static void
mock_table_relation_estimate_size(Relation rel, int32 *attr_widths, BlockNumber *pages, double *tuples, double *allvisfrac)
{
	*pages = mock_heap_pages;
	*tuples = mock_heap_tuples;
	*allvisfrac = 1.0;
}
static TableScanDescData mock_scan;
static ItemPointerData mock_scan_lo;
static uint64 mock_scan_rows_left;
static TupleTableSlot mock_slot;
static ExprContext mock_expr;
static EState mock_estate = {.es_per_tuple_exprcontext = &mock_expr};
static TableScanDesc
mock_scan_begin(Relation heap, Snapshot snapshot, int nkeys, ScanKey key, ParallelTableScanDesc pscan, uint32 flags)
{
	mock_scan = (TableScanDescData) {.rs_rd = heap,.rs_flags = flags};
	return &mock_scan;
}
static void
mock_scan_end(TableScanDesc scan)
{}
static void
mock_scan_set_tidrange(TableScanDesc scan, ItemPointer lo, ItemPointer hi)
{
	mock_scan_lo = *lo;
	mock_scan_rows_left = (uint64) (ItemPointerGetBlockNumber(hi) - ItemPointerGetBlockNumber(lo) + 1) *
		(uint64) ceil(mock_heap_tuples / mock_heap_pages);
}
static bool
mock_scan_getnextslot(TableScanDesc scan, ScanDirection dir, TupleTableSlot *slot)
{
	if (mock_scan_rows_left == 0)
		return false;
	mock_scan_rows_left--;
	slot->tts_tid = mock_scan_lo;
	mock_sample_rows_seen++;
	return true;
}
static const TableAmRoutine mock_tableam = {
	.relation_estimate_size = mock_table_relation_estimate_size,
	.scan_begin = mock_scan_begin,
	.scan_end = mock_scan_end,
	.scan_set_tidrange = mock_scan_set_tidrange,
	.scan_getnextslot_tidrange = mock_scan_getnextslot
};
Snapshot
GetTransactionSnapshot(void)
{
	return NULL;
}
Snapshot
RegisterSnapshot(Snapshot snapshot)
{
	return snapshot;
}
void
UnregisterSnapshot(Snapshot snapshot)
{}
EState *
CreateExecutorState(void)
{
	return &mock_estate;
}
void
FreeExecutorState(EState *estate)
{}
ExprState *
ExecPrepareQual(List *qual, EState *estate)
{
	SIFT_CHECK(qual == NIL);
	return NULL;
}
TupleTableSlot *
table_slot_create(Relation rel, List **reglist)
{
	return &mock_slot;
}
void
ExecDropSingleTupleTableSlot(TupleTableSlot *slot)
{}
void
FormIndexDatum(IndexInfo *info, TupleTableSlot *slot, EState *estate, Datum *values, bool *isnull)
{
	values[0] = Int64GetDatum(((uint64) mock_sample_rows_seen * UINT64CONST(2654435761)) & UINT64CONST(0x7FFFFFFF));
	isnull[0] = false;
}

BlockNumber
smgrnblocks(SMgrRelation reln, ForkNumber forknum)
{
	return mock_heap_pages;
}

BlockNumber
RelationGetNumberOfBlocksInFork(Relation relation, ForkNumber forkNum)
{
	return mock_heap_pages;
}

SiftColRel *
sift_col_rel(Relation index)
{
	return &mock_col_rel;
}

void
sift_col_shred_reset_keys(SiftColShredAdapter *a)
{
}

void
sift_f2_progress_phase(int phase)
{
}

void
sift_f2_row(Relation index, SiftF2Rel *f, MemoryContext cx, const ItemPointerData *tid,
			const Datum *values, const bool *isnull, SiftCell *cells, SiftCell **elem, uint8 *key)
{
	cells[0] = (SiftCell) {.isnull = isnull[0],.i = DatumGetInt64(values[0])};
	sift_row_key_prefix(&f->spec, cells, key);
}

void
sift_f2_key_of(const SiftColRel *r, const SiftF2Rel *f, SiftCell *cells, const ItemPointerData *tid,
			   const Datum *values, const bool *isnull, uint8 *key)
{
	cells[0] = (SiftCell) {.isnull = isnull[0],.i = DatumGetInt64(values[0])};
	sift_row_key_prefix(&f->spec, cells, key);
}

Size
sift_f2_stage_measure_slice(const SiftRowBuf *rb, const SiftPartSpec *spec)
{
	return (Size) ((double) rb->n * mock_sample_comp_bpr);
}

uint64
sift_manifest_split_empty(Relation rel, const uint8 (*keys)[SIFT_BOUND_BYTES], int n)
{
	uint64		first = mock_manifest_splits + 2;

	mock_manifest_splits += n;
	return first;
}

void
sift_f2_build_stats_monotonic(void)
{
}

static double
now_ms(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (double) ts.tv_sec * 1000.0 + (double) ts.tv_nsec / 1e6;
}

static void
test_c1_stream_km_str_uaf(void)
{
	SiftCellKind kinds[2] = {SIFT_CELL_INT, SIFT_CELL_STR};
	uint8		hints[2] = {SIFT_CHINT_AUTO, SIFT_CHINT_AUTO};
	uint16		sort_cols[2] = {0, 1};
	SiftF2Rel	f = {
		.ncols = 2,.kinds = kinds,.hints = hints,.nkey = 2,.key_cols = {0, 1},
		.spec = {.ncols = 2,.kinds = kinds,.nsort = 2,.sort_cols = sort_cols}
	};
	SiftPartStreamWriter w = {0};
	void	   *marks;
	uint64		marks_len = 0;
	SiftKeyMarks km;

	w.f = &f;
	w.cx = CurrentMemoryContext;
	w.has_km_spec = true;
	w.km_spec = (SiftKeySpec) {
		.ncols = 2,.key_bytes = SIFT_KEY_BYTES_MAX,
		.cols = {{.kind = SIFT_KK_INT8}, {.kind = SIFT_KK_TEXT}}
	};
	w.km_builder = sift_key_marks_begin(&w.km_spec, true);

	/* Granule 0: grp = 1, string keys in a palloc'd arena freed right after flush */
	{
		int64		g0_i[3] = {1, 1, 1};
		char	   *s0 = palloc(16);
		char	   *s1 = palloc(16);
		char	   *s2 = palloc(16);
		const char *g0_s[3] = {s0, s1, s2};
		uint32		g0_len[3] = {8, 8, 8};
		SiftColIn	gcols[2] = {
			{.kind = SIFT_CELL_INT,.i = g0_i},
			{.kind = SIFT_CELL_STR,.s = g0_s,.slen = g0_len}
		};

		memcpy(s0, "alpha_00", 8);
		memcpy(s1, "alpha_01", 8);
		memcpy(s2, "alpha_02", 8);
		sift_stream_km_add(&w, gcols, 3);
		SIFT_CHECK(!w.km_broken);

		/* Simulate sift_build_rowbuf_reset() + CLOBBER_FREED_MEMORY */
		memset(s0, 0x7F, 16);
		memset(s1, 0x7F, 16);
		memset(s2, 0x7F, 16);
		pfree(s0);
		pfree(s1);
		pfree(s2);
	}

	/* Granule 1: same grp = 1, lexicographically greater string keys */
	{
		int64		g1_i[3] = {1, 1, 1};
		char	   *s0 = palloc(16);
		char	   *s1 = palloc(16);
		char	   *s2 = palloc(16);
		const char *g1_s[3] = {s0, s1, s2};
		uint32		g1_len[3] = {7, 7, 7};
		SiftColIn	gcols[2] = {
			{.kind = SIFT_CELL_INT,.i = g1_i},
			{.kind = SIFT_CELL_STR,.s = g1_s,.slen = g1_len}
		};

		memcpy(s0, "beta_00", 7);
		memcpy(s1, "beta_01", 7);
		memcpy(s2, "beta_02", 7);
		sift_stream_km_add(&w, gcols, 3);
		SIFT_CHECKF(!w.km_broken, "C1: granule 1 string key_marks broke after granule 0 rowbuf reset (dangling prev_km)");

		memset(s0, 0x7F, 16);
		memset(s1, 0x7F, 16);
		memset(s2, 0x7F, 16);
		pfree(s0);
		pfree(s1);
		pfree(s2);
	}

	/* Granule 2: empty string edge case + next group */
	{
		int64		g2_i[2] = {2, 2};
		char	   *s0 = palloc(4);
		char	   *s1 = palloc(8);
		const char *g2_s[2] = {s0, s1};
		uint32		g2_len[2] = {0, 5};
		SiftColIn	gcols[2] = {
			{.kind = SIFT_CELL_INT,.i = g2_i},
			{.kind = SIFT_CELL_STR,.s = g2_s,.slen = g2_len}
		};

		memcpy(s1, "gamma", 5);
		sift_stream_km_add(&w, gcols, 2);
		SIFT_CHECKF(!w.km_broken, "C1: granule 2 string key_marks broke");
		pfree(s0);
		pfree(s1);
	}

	marks = sift_key_marks_finish(w.km_builder, &marks_len);
	if (!w.km_broken)
	{
		SIFT_CHECKF(sift_key_marks_open(marks, marks_len, &w.km_spec, 3, &km) == NULL, "C1: key_marks_open failed");
		SIFT_CHECKF(sift_key_marks_check(&km) == NULL, "C1: key_marks_check failed");
	}
	pfree(marks);
}

static void
test_h5_stage_dsa_tranche_reuse(void)
{
	FormData_pg_class heap_cls = {0};
	FormData_pg_class idx_cls = {0};
	FormData_pg_index idx_index = {0};
	RelationData heap = {.rd_id = 1001,.rd_rel = &heap_cls,.rd_tableam = &mock_tableam};
	RelationData idx = {.rd_id = 1002,.rd_rel = &idx_cls,.rd_index = &idx_index};
	IndexInfo	info = {.ii_ParallelWorkers = 2,.ii_Unique = false,.ii_Concurrent = false};
	IndexBuildResult res = {0};
	SiftF2BuildRange ranges[2] = {0};
	SiftF2Build leader = {.heap = &heap,.index = &idx,.ranges = 2,.splits = ranges,.est_comp_bytes = 1024 * 1024};

	mock_shmem_n = 0;
	mock_new_tranche_calls = 0;
	mock_register_tranche_calls = 0;
	mock_dsa_create_calls = 0;

	for (int i = 0; i < 300; i++)
		(void) sift_f2_build_par(&heap, &idx, &info, &leader, &res);

	SIFT_CHECKF(mock_dsa_create_calls == 300, "expected 300 DSA creates, got %d", mock_dsa_create_calls);
	SIFT_CHECKF(mock_new_tranche_calls == 1,
				"H5: LWLockNewTrancheId called %d times across 300 builds (expected 1)", mock_new_tranche_calls);
	{
		bool		all_same = true;

		for (int i = 1; i < 300; i++)
			if (mock_dsa_tranche_seen[i] != mock_dsa_tranche_seen[0])
				all_same = false;
		SIFT_CHECKF(all_same, "H5: tranche_id changed across builds (build 0=%d, build 299=%d)",
					mock_dsa_tranche_seen[0], mock_dsa_tranche_seen[299]);
	}
	/* Also simulate 300 independent backends calling sift_tranche_shared() directly (no static cache) */
	for (int i = 0; i < 300; i++)
	{
		int			t = sift_tranche_shared("sift_f2_build_dsa");

		SIFT_CHECKF(t == mock_dsa_tranche_seen[0],
					"H5: backend %d sift_tranche_shared returned %d != %d", i, t, mock_dsa_tranche_seen[0]);
	}
	SIFT_CHECKF(mock_new_tranche_calls == 1,
				"H5: multi-backend sift_tranche_shared called LWLockNewTrancheId %d times (expected 1)",
				mock_new_tranche_calls);
}

static void
test_h6a_stream_vers_partbuf(void)
{
	SiftPartStreamWriter w = {0};

	SIFT_CHECKF(sizeof(w.vers.len) == sizeof(uint64),
				"H6a: SiftPartStreamWriter.vers.len is %zu bytes (StringInfoData 1 GiB cap), expected 8 bytes (SiftPartBuf)",
				sizeof(w.vers.len));
	for (uint32 i = 0; i < 1024; i++)
	{
		SiftRowVer	rv = {1000 + i, i};

		sift_part_buf_append(&w.vers, &rv, sizeof(rv));
	}
	SIFT_CHECK(w.vers.len == 1024 * sizeof(SiftRowVer));
	SIFT_CHECK(w.vers.cap >= w.vers.len);
	{
		const SiftRowVer *v = (const SiftRowVer *) w.vers.data;

		SIFT_CHECK(v[0].xmin == 1000 && v[0].cmin == 0);
		SIFT_CHECK(v[1023].xmin == 2023 && v[1023].cmin == 1023);
	}
	sift_part_buf_free(&w.vers);
}

static void
test_t3_6_stream_write_bytes(void)
{
	const uint64 total_len = 4 * 1024 * 1024 + 12345;	/* > 4 MiB, misaligned tail */
	uint8	   *src = malloc(total_len);
	SiftPartStreamWriter w = {0};
	uint64		off = 0;

	SIFT_CHECK(src != NULL);
	for (uint64 i = 0; i < total_len; i++)
		src[i] = (uint8) ((i * 131 + (i >> 8)) & 0xFF);

	mock_stream_captured_len = 0;
	mock_stream_pages_emitted = 0;
	mock_stream_len_changes = 0;
	mock_stream_last_len = 0;
	mock_stream_w = &w;
	w.cx = CurrentMemoryContext;
	w.est_pages = SIFT_PAYLOAD_PAGES(total_len) + 64;

	/* First write below SIFT_STREAM_STAGE_BYTES stays buffered */
	sift_stream_write_bytes(&w, src, 100000, false, 0);
	off += 100000;
	SIFT_CHECK(!w.streaming_started && mock_stream_pages_emitted == 0);

	/* Second write crosses SIFT_STREAM_STAGE_BYTES and streams > 4 MiB in one call */
	sift_stream_write_bytes(&w, src + off, total_len - off - 4097, false, 0);
	off = total_len - 4097;

	/* Cursor advance must not shift/shrink stream_buf on every emitted page */
	SIFT_CHECKF(mock_stream_len_changes == 0,
				"T3-6: stream_buf shifted/shrunk %llu times during single write_bytes call (O(L^2) per-page memmove)",
				(unsigned long long) mock_stream_len_changes);
	SIFT_CHECK(w.stream_buf.len < SIFT_PAGE_PAYLOAD);

	/* Final write with finishing = true + tail_pages */
	mock_stream_w = NULL;
	sift_stream_write_bytes(&w, src + off, 4097, true, 2);
	if (w.stream_buf.len > 0)
	{
		sift_stream_emit_page(&w, w.stream_buf.data, (uint32) w.stream_buf.len, true, 1);
		w.stream_buf.len = 0;
	}

	SIFT_CHECK(w.streaming_started);
	SIFT_CHECKF(w.stream_off == total_len, "stream_off=%llu != %llu",
				(unsigned long long) w.stream_off, (unsigned long long) total_len);
	SIFT_CHECKF(mock_stream_captured_len == total_len, "captured=%llu != %llu",
				(unsigned long long) mock_stream_captured_len, (unsigned long long) total_len);
	SIFT_CHECKF(memcmp(mock_stream_captured, src, total_len) == 0, "T3-6: emitted page bytes differ from input");

	sift_part_buf_free(&w.stream_buf);
	if (w.extents != NULL)
		pfree(w.extents);
	free(mock_stream_captured);
	mock_stream_captured = NULL;
	mock_stream_captured_cap = 0;
	free(src);
}

static void
test_t3_18b_collect_part_slices_indexed(void)
{
	const int	nparts = 2048;
	const int	nworkers = 4;
	const int	flushes = 4;
	SiftF2StageWorkerSlot slots[4] = {{0}};
	dsa_area   *dummy_dsa = (dsa_area *) 1;
	SiftF2Stage reader = {0};

	mock_dsa_reset();

	for (int w = 0; w < nworkers; w++)
	{
		SiftF2Stage st = {0};
		int			total = nparts * flushes;

		st.nparts = nparts;
		st.parallel = true;
		st.worker_id = w;
		st.nparticipants = nworkers;
		st.dsa = dummy_dsa;
		st.slots = slots;
		st.nbuckets = 1;
		st.spill_buckets = palloc0(sizeof(BufFile *));
		st.local = palloc((Size) total * sizeof(StageLocalSlice));
		st.caplocal = total;
		st.part_head = palloc((Size) nparts * sizeof(int));
		st.in_ram_bytes = palloc0((Size) nparts * sizeof(Size));
		for (int p = 0; p < nparts; p++)
			st.part_head[p] = -1;

		/* Interleaved flushes: flush 0 emits part 0..nparts-1, flush 1 emits part 0..nparts-1, ... */
		for (int fl = 0; fl < flushes; fl++)
		{
			for (int p = 0; p < nparts; p++)
			{
				int			idx = st.nlocal++;

				st.local[idx].s = (SiftF2StageSlice) {
					.part_idx = (uint32) p,
					.worker_id = (uint32) w,
					.nrows = (uint32) (10 + fl),
					.comp_len = (uint32) (100 + p + w)
				};
				st.local[idx].next_in_part = st.part_head[p];
				st.part_head[p] = idx;
			}
		}

		sift_f2_stage_scan_done(&st);
		pfree(st.spill_buckets);

		/* Verify published DSA array is grouped monotonically by part_idx */
		{
			const SiftF2StageSlice *ws = dsa_get_address(dummy_dsa, slots[w].slices_dp);
			bool		sorted = true;

			for (uint32 i = 1; i < slots[w].nslices; i++)
			{
				if (ws[i].part_idx < ws[i - 1].part_idx)
				{
					sorted = false;
					break;
				}
			}
			SIFT_CHECKF(sorted, "T3-18b: worker %d slices_dp is not indexed/sorted by part_idx at scan_done", w);
		}
	}

	/* Verify sift_f2_stage_collect_slices returns exact slices/rows/bytes for every partition */
	reader.nparts = nparts;
	reader.parallel = true;
	reader.nparticipants = nworkers;
	reader.dsa = dummy_dsa;
	reader.slots = slots;

	for (int p = 0; p < nparts; p++)
	{
		SiftF2StageSlice *out = NULL;
		uint64		rows = 0,
					bytes = 0;
		uint64		exp_rows = (uint64) nworkers * (10 + 11 + 12 + 13);
		uint64		exp_bytes = 0;
		int			k = sift_f2_stage_collect_slices(&reader, p, &out, &rows, &bytes);

		for (int w = 0; w < nworkers; w++)
			exp_bytes += (uint64) flushes * (uint64) (100 + p + w);
		SIFT_CHECKF(k == nworkers * flushes, "part %d: got %d slices, expected %d", p, k, nworkers * flushes);
		SIFT_CHECKF(rows == exp_rows, "part %d: rows=%llu != %llu",
					p, (unsigned long long) rows, (unsigned long long) exp_rows);
		SIFT_CHECKF(bytes == exp_bytes, "part %d: bytes=%llu != %llu",
					p, (unsigned long long) bytes, (unsigned long long) exp_bytes);
		for (int i = 0; i < k; i++)
			SIFT_CHECK(out[i].part_idx == (uint32) p);
		pfree(out);
	}

	mock_dsa_reset();
}

static void
test_t4_18b_sample_capacity_scaling(void)
{
	SiftCellKind kinds[1] = {SIFT_CELL_INT};
	uint16		sort_cols[1] = {0};
	SiftF2Rel	f = {
		.ncols = 1,.kinds = kinds,.nkey = 1,.key_cols = {0},
		.spec = {.ncols = 1,.kinds = kinds,.nsort = 1,.sort_cols = sort_cols}
	};
	SMgrRelationData smgr = {0};
	FormData_pg_class heap_cls = {0};
	RelationData heap = {.rd_id = 2001,.rd_rel = &heap_cls,.rd_smgr = &smgr,.rd_tableam = &mock_tableam};
	RelationData idx = {.rd_id = 2002};
	IndexInfo	info = {0};
	SiftCell	cells[1] = {{0}};
	SiftCell   *elem[1] = {NULL};
	const struct
	{
		uint64		gib;
		double		tuples;
		int			min_rows, max_rows, min_parts, max_parts;
	} cases[] = {
		{1024, 1e10, SIFT_BUILD_SAMPLE_ROWS + 1, INT_MAX, 4097, SIFT_BUILD_MAX_PARTS},
		{10, 1e8, SIFT_BUILD_SAMPLE_ROWS, SIFT_BUILD_SAMPLE_ROWS, 50, 100}
	};

	for (int i = 0; i < lengthof(cases); i++)
	{
		SiftF2BuildRange *initial = palloc0(sizeof(*initial));
		BuildState bs = {.heap = &heap,.index = &idx,.f = &f,.cx = CurrentMemoryContext,.rowcxt = CurrentMemoryContext,
			.cells = cells,.elem = elem,.budget = (uint64) 256 << 20,.nparticipants = 1,.ranges = 1,.splits = initial};
		SiftColSample plan;

		initial->id = 1;
		mock_heap_pages = (BlockNumber) ((cases[i].gib << 30) / BLCKSZ);
		mock_heap_tuples = cases[i].tuples;
		mock_sample_rows_seen = 0;
		mock_manifest_splits = 0;
		plan = build_sample_plan(bs.heap, bs.budget, info.ii_Concurrent);
		build_ranges(&bs, &info, &plan);
		SIFT_CHECKF(mock_sample_rows_seen >= cases[i].min_rows && mock_sample_rows_seen <= cases[i].max_rows,
					"%llu GiB build sampled %d rows", (unsigned long long) cases[i].gib, mock_sample_rows_seen);
		SIFT_CHECKF(bs.ranges >= cases[i].min_parts && bs.ranges <= cases[i].max_parts,
					"%llu GiB build produced %d partitions", (unsigned long long) cases[i].gib, bs.ranges);
		SIFT_CHECK(bs.ranges == mock_manifest_splits + 1);
		pfree((void *) bs.splits);
	}
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_f2_granule_rows] = SIFT_GRANULE_ROWS;
	sift_limit_eff[SIFT_LIM_rowbuf_rows] = ROWBUF_MAX_ROWS;
	sift_limit_eff[SIFT_LIM_rowbuf_elems] = ROWBUF_MAX_ELEMS;
	pgshim_keep();

	test_c1_stream_km_str_uaf();
	test_h5_stage_dsa_tranche_reuse();
	test_h6a_stream_vers_partbuf();
	test_t3_6_stream_write_bytes();
	test_t3_18b_collect_part_slices_indexed();
	test_t4_18b_sample_capacity_scaling();

	return sift_check_summary();
}
