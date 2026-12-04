/*
 * test/unit/col/f2/vac_sparse.c - hoisted global sparse VACUUM (col/f2/vac_sparse.c):
 *   - sift_vac_sparse_collect materializes sorted dead TIDs up to SIFT_SPARSE_VACUUM_BLOCKS and falls back above it
 *   - sift_vac_sparse_collect gives up after its warm-up blocks when every offset is dead (the projection overflows max_dead)
 *   - sift_vac_sparse_probe_hash probes SEC_TID_HASH (V2 and V3) in hash-bucket order, verifies _tid, and skips DV-dead & col_delta-superseded rows
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/vac_sparse.h"
#include "col/f2/tid/hash.h"

static FormData_pg_class rel_form = {.relkind = RELKIND_INDEX};
static RelationData fake_rel = {.rd_rel = &rel_form};

static const char *mock_sec_data;
static uint64 mock_sec_len;
static const uint64 *mock_tids;
static const int *mock_gstart;
static int	mock_range_calls;

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	static SiftSecDirEntry se;

	if (tag != SEC_TID_HASH)
		return NULL;
	se = (SiftSecDirEntry) {.tag = tag,.len = mock_sec_len};
	return &se;
}

void
sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, void *dst)
{
	SIFT_CHECKF(off + len <= mock_sec_len, "section read OOB");
	memcpy(dst, mock_sec_data + off, len);
}

void
sift_part_read_ranges(Relation rel, const SiftPart *part, const SiftByteRange *ranges, int n, char *dst_base, SiftIoMode mode)
{
	mock_range_calls++;
	SIFT_CHECK(mode == SIFT_IOS_MAINT_SEQ);
	for (int i = 0; i < n; i++)
	{
		SIFT_CHECKF(ranges[i].off + ranges[i].len <= mock_sec_len, "range read OOB");
		memcpy(dst_base + ranges[i].dst_off, mock_sec_data + ranges[i].off, ranges[i].len);
	}
}

uint64 *
sift_part_read_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g)
{
	uint16		n = dir[g].nrows;
	uint64	   *out = palloc(Max(n, 1) * sizeof(uint64));

	for (uint16 r = 0; r < n; r++)
		out[r] = mock_tids[mock_gstart[g] + r];
	return out;
}

const char *
sift_index_ident(Relation index)
{
	return "facts_idx";
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return (Size) (64 << 20);
}

typedef struct RecordedDead
{
	uint64		tids[64];
	int			n;
} RecordedDead;

static void
record_cb(void *arg, SiftPendDelRec rec)
{
	RecordedDead *rd = arg;

	SIFT_CHECK(rd->n < 64);
	rd->tids[rd->n++] = rec.tid;
}

static uint64 cb_dead_set[4];
static int cb_dead_n;

static bool
test_vac_cb(ItemPointer tid, void *state)
{
	uint64		t = sift_f2_tid(tid);

	for (int i = 0; i < cb_dead_n; i++)
		if (cb_dead_set[i] == t)
			return true;
	return false;
}

static void
test_collect(void)
{
	SiftVmDirtySet vm;
	uint64		words[2] = {~UINT64CONST(0), ~UINT64CONST(0)};
	uint64	   *out = NULL;
	int			nout = 0;

	sift_vm_dirty_init(&vm, 64);
	/* Mark blocks 3 and 27 as dirty (00 bits for those blocks, all-visible 01 bits for others). */
	words[0] = SIFT_VM_ALL_VISIBLE_BITS & ~(UINT64CONST(3) << (3 * 2)) & ~(UINT64CONST(3) << (27 * 2));
	words[1] = SIFT_VM_ALL_VISIBLE_BITS;
	sift_vm_dirty_scan_words(&vm, 0, words, 2);

	cb_dead_set[0] = (UINT64CONST(3) << 16) | 5;
	cb_dead_set[1] = (UINT64CONST(27) << 16) | 12;
	cb_dead_n = 2;

	SIFT_CHECK(sift_vac_sparse_collect(&vm, test_vac_cb, NULL, &out, &nout));
	SIFT_CHECKF(nout == 2 && out[0] == cb_dead_set[0] && out[1] == cb_dead_set[1],
				"collect got %d tids", nout);
	pfree(out);
	sift_vm_dirty_free(&vm);
}

static uint64 dense_probes;

static bool
dense_vac_cb(ItemPointer tid, void *state)
{
	dense_probes++;
	return true;
}

static void
test_collect_dense_bails(void)
{
	const BlockNumber nheap = 1U << 19;
	const int	nwords = (int) (nheap / SIFT_VM_BLOCKS_PER_WORD);
	uint64	   *words = malloc((size_t) nwords * sizeof(uint64));
	SiftVmDirtySet vm;
	uint64	   *out = NULL;
	int			nout = 0;

	for (int w = 0; w < nwords; w++)
		words[w] = SIFT_VM_ALL_VISIBLE_BITS & ~UINT64CONST(3) & ~(UINT64CONST(3) << 32);
	sift_vm_dirty_init(&vm, nheap);
	sift_vm_dirty_scan_words(&vm, 0, words, nwords);
	dense_probes = 0;
	SIFT_CHECK(!sift_vac_sparse_collect(&vm, dense_vac_cb, NULL, &out, &nout));
	SIFT_CHECK(out == NULL && nout == 0);
	SIFT_CHECKF(dense_probes <= (uint64) 33 * MaxHeapTuplesPerPage, "dense collect probed %llu offsets", (unsigned long long) dense_probes);
	sift_vm_dirty_free(&vm);
	free(words);
}

static void
run_probe_hash_case(int ng, bool check_dv_and_remap)
{
	const int	nrows = ng;
	uint64	   *tids = malloc((size_t) nrows * sizeof(uint64));
	int		   *gstart = malloc((size_t) (ng + 1) * sizeof(int));
	SiftGranuleDesc *dir = malloc((size_t) ng * sizeof(SiftGranuleDesc));
	uint16		sort_cols[1] = {0};
	SiftPartColIdentity col_ids[1] = {{.attnum = 1}};
	SiftRows	rows = {.nrows = nrows,.ncols = 1,.nsort = 1,.sort_cols = sort_cols,.ncol_ids = 1,.col_ids = col_ids,.tid = tids};
	uint64		len = 0;
	char	   *sec;
	SiftPart	part = {.hdr = {.part_gen = 42,.nrows = nrows,.ngranules = ng}};
	SiftPartDesc desc = {.part_gen = 42,.nrows = nrows,.ngranules = ng};
	uint64		probes[6];
	int			nprobes = 0;
	uint64		probes_done = 0;
	RecordedDead rd = {0};
	SiftDv		dv = {.part_gen = 42,.ngranules = ng};
	SiftDvGran	dvg = {.granule_id = 1,.granule_rows = 1,.ndead = 1};
	uint16		dv_row = 0;
	SiftDvXmaxEntry dv_xmax = {InvalidTransactionId, 0};
	SiftCdRemap remap_slot = {.part_gen = 42,.granule_id = 2,.row = 0,.new_tid = 999999999ULL,.seq = 1};
	SiftCdRemapMap rm = {.n = 1,.slot = &remap_slot,.by_new = &remap_slot};

	for (int g = 0; g < ng; g++)
	{
		gstart[g] = g;
		tids[g] = ((uint64) (g + 1) << 16) | (uint64) (1 + (g % 200));
		dir[g] = (SiftGranuleDesc) {.row_base = (uint32) g,.nrows = 1};
	}
	gstart[ng] = nrows;

	sec = sift_tid_hash_build(&rows, 1, gstart, ng, false, &len);
	SIFT_CHECK(sec != NULL);
	mock_sec_data = sec;
	mock_sec_len = len;
	mock_tids = tids;
	mock_gstart = gstart;
	mock_range_calls = 0;

	probes[nprobes++] = tids[0];
	probes[nprobes++] = tids[1]; /* dead in DV when check_dv_and_remap */
	probes[nprobes++] = tids[2]; /* superseded by rm when check_dv_and_remap */
	probes[nprobes++] = tids[ng - 1];
	probes[nprobes++] = ((uint64) (ng + 100) << 16) | 7; /* absent */

	if (check_dv_and_remap)
	{
		dvg.rows = &dv_row;
		dvg.xmax = &dv_xmax;
		dv.ndirty = 1;
		dv.gran = &dvg;
	}

	sift_vac_sparse_probe_hash(&fake_rel, &part, &desc, dir,
							   check_dv_and_remap ? &dv : NULL,
							   check_dv_and_remap ? &rm : NULL,
							   probes, nprobes, record_cb, &rd, &probes_done);

	SIFT_CHECKF(probes_done == (uint64) nprobes, "probes_done=%llu", (unsigned long long) probes_done);
	SIFT_CHECKF(mock_range_calls >= 2, "expected batched range reads, got %d", mock_range_calls);
	if (check_dv_and_remap)
	{
		SIFT_CHECKF(rd.n == 2, "expected 2 live hits (tids[0] and tids[ng-1]), got %d", rd.n);
		SIFT_CHECK((rd.tids[0] == tids[0] && rd.tids[1] == tids[ng - 1]) ||
				   (rd.tids[1] == tids[0] && rd.tids[0] == tids[ng - 1]));
	}
	else
	{
		SIFT_CHECKF(rd.n == 4, "expected 4 live hits, got %d", rd.n);
	}
	pfree(sec);
	free(tids);
	free(gstart);
	free(dir);
}

static void
run_all(void *arg)
{
	test_collect();
	test_collect_dense_bails();
	run_probe_hash_case(4096, true);  /* V2 SEC_TID_HASH + DV + col_delta supersede */
	run_probe_hash_case(70000, false); /* V3 SEC_TID_HASH (> 65,536 granules) */
}

int
main(void)
{
	SIFT_CHECKF(pgshim_try(run_all, NULL), "vac_sparse failed: %s", pgshim_errmsg);
	return sift_check_summary();
}
