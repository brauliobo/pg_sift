/*
 * test/unit/bm25/step_safety.c - busy claims during merge selection
 * and H12b (pack_doc huge allocation past MaxAllocSize).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

Oid			MyDatabaseId = 1;
int			temp_file_limit = -1;

#include "core/sift.h"

static SiftOptions stub_opts = {
	.write_buffer_limit = 1024,
	.merge_fanin = 4,
	.dead_rewrite_pct = 50,
	.vacuum_segments = 2,
};

static const SiftOptions *
test_sift_index_options(Relation index)
{
	return &stub_opts;
}

#define sift_index_options test_sift_index_options
#include "host_pg/bm25_step.c"
#undef sift_index_options

static int	dir_read_calls;
static int	claim_calls;
static Size reader_budget = (Size) 64 * 1024 * 1024;
static int	test_range_workers = 0;

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return reader_budget;
}

Size
sift_mem_par_budget(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return reader_budget / Max(nparticipants, 1) / Max(noperators, 1);
}

int
sift_merge_range_workers(void)
{
	return test_range_workers;
}

bool
sift_store_meta_has_flag(Relation index, uint32 flag)
{
	return false;
}

void
sift_maint_wake_here(void)
{
}

uint32
sift_dir_version(Relation index)
{
	return dir_read_calls;
}

SiftDirSnapshot *
sift_dir_read(Relation index)
{
	int			nsegs = 16;
	SiftDirSnapshot *snap = palloc0(sizeof(SiftDirSnapshot) + nsegs * sizeof(SiftSegEntry));

	snap->version = ++dir_read_calls;
	snap->nsegs = nsegs;
	for (int i = 0; i < nsegs; i++)
	{
		snap->segs[i].gen = i + 1;
		snap->segs[i].kind = SIFT_SEG_IMMUTABLE;
		snap->segs[i].bytes = 4096;
	}
	return snap;
}

void
sift_dir_free(SiftDirSnapshot *snap)
{
	if (snap->chain != NULL)
		pfree(snap->chain);
	pfree(snap);
}

LockAcquireResult
LockAcquire(const LOCKTAG *locktag, LOCKMODE lockmode, bool sessionLock, bool dontWait)
{
	claim_calls++;
	return LOCKACQUIRE_NOT_AVAIL;
}

bool
LockRelease(const LOCKTAG *locktag, LOCKMODE lockmode, bool sessionLock)
{
	return true;
}

static void
check_merge_busy(void *arg)
{
	RelationData fake = {0};
	uint64		busy = 0;
	SiftStepResult r;

	fake.rd_id = 42;
	dir_read_calls = 0;
	claim_calls = 0;
	r = merge_next(&fake, false, SIFT_GOAL_ANY, false, &busy);
	SIFT_CHECKF(r == SIFT_STEP_IDLE, "expected SIFT_STEP_IDLE, got %d", (int) r);
	SIFT_CHECKF(busy == 1, "expected first busy gen 1, got %llu", (unsigned long long) busy);
	SIFT_CHECKF(dir_read_calls == 1, "expected one load, got %d", dir_read_calls);
	SIFT_CHECKF(claim_calls == 13, "expected 13 busy generations before fewer than four remain, got %d", claim_calls);
}

static void
pick_with_budget(void *arg)
{
	SiftDirSnapshot *snap = sift_dir_read(NULL);
	MergeSel	sel = {.seg = palloc(snap->nsegs * sizeof(SiftSegEntry))};

	*(int *) arg = pick_merge(NULL, snap, false, SIFT_GOAL_ANY, &sel);
}

static void
check_reader_pair(void)
{
	SiftSegReadPlan plan = {0};
	SiftSegEntry e = {0};
	Size		lo = 0,
				hi = reader_budget,
				saved = reader_budget;
	int			n = 0;

	sift_seg_read_plan_add(&plan, &e);
	sift_seg_read_plan_add(&plan, &e);
	while (lo + 1 < hi)
	{
		Size		mid = lo + (hi - lo) / 2;

		if (sift_seg_read_plan_fits(&plan, mid))
			hi = mid;
		else
			lo = mid;
	}
	reader_budget = 64 * 1024;
	SIFT_CHECKF(pgshim_try(pick_with_budget, &n) && n == 2, "minimum pair admitted at 64kB: %d, %s", n, pgshim_errmsg);
	pgshim_reset();
	reader_budget = lo;
	SIFT_CHECKF(pgshim_try(pick_with_budget, &n) && n == 2, "minimum pair admitted below reader plan budget: %d, %s", n, pgshim_errmsg);
	pgshim_reset();
	reader_budget = hi;
	SIFT_CHECKF(pgshim_try(pick_with_budget, &n) && n == 2, "pair at its budget: %d, %s", n, pgshim_errmsg);
	pgshim_reset();
	reader_budget = saved;
	SIFT_CHECKF(pgshim_try(pick_with_budget, &n) && n == 8, "full tier admitted with room: %d, %s", n, pgshim_errmsg);
	pgshim_reset();
}

static void
check_merge_sequence(void *arg)
{
	SiftDirSnapshot *snap = palloc0(sizeof(SiftDirSnapshot) + 6 * sizeof(SiftSegEntry));
	SiftDirSnapshot *fresh = palloc0(sizeof(SiftDirSnapshot) + 6 * sizeof(SiftSegEntry));
	SiftMergePolicy policy = {.tier_base = 1,.fanin = 2,.max_merge_bytes = 12};
	SiftSegEntry inputs[6],
				expected[6];

	for (unsigned shape = 0; shape < (1U << 12); shape++)
	{
		SiftMergeQueue q = {0};
		SiftMergePolicy retained = policy;
		uint64		gen = 7;

		retained.queue = &q;
		snap->nsegs = fresh->nsegs = 6;
		for (int i = 0; i < 6; i++)
			snap->segs[i] = fresh->segs[i] = (SiftSegEntry) {
				.kind = SIFT_SEG_IMMUTABLE,.gen = i + 1,.bytes = 1U << ((shape >> (2 * i)) & 3)
			};
		for (;;)
		{
			int			n = sift_merge_pick(NULL, &retained, snap, false, inputs);
			int			want = sift_merge_pick(NULL, &policy, fresh, false, expected);
			int			k = 0;
			bool		written = shape % 3 != 0,
						placed = false;
			SiftSegEntry out = {.kind = SIFT_SEG_IMMUTABLE,.gen = gen++};

			SIFT_CHECKF(n == want && !memcmp(inputs, expected, n * sizeof(*inputs)), "stale pick for shape %u", shape);
			if (!n)
				break;
			n = Min(n, 2 + (int) (shape % 3));
			for (int i = 0; i < n; i++)
				out.bytes += inputs[i].bytes;
			for (int i = 0; i < fresh->nsegs; i++)
			{
				int			j = 0;

				while (j < n && inputs[j].gen != fresh->segs[i].gen)
					j++;
				if (j == n)
					fresh->segs[k++] = fresh->segs[i];
				else if (written && !placed)
				{
					fresh->segs[k++] = out;
					placed = true;
				}
			}
			fresh->nsegs = k;
			sift_merge_replace(&q, snap, n, written ? &out : NULL);
		}
		pfree(q.order);
	}
	pfree(fresh);
	pfree(snap);
}

static void
check_merge_overlap(void)
{
	SiftSegEntry segs[10] = {0};
	int			n = 0;

	for (uint32 lo = 0; lo < 4; lo++)
		for (uint32 hi = lo; hi < 4; hi++)
			segs[n++] = (SiftSegEntry) {.sb_lo = lo, .sb_hi = hi};
	for (unsigned mask = 1; mask < (1U << n); mask++)
	{
		SiftSegReadPlan plan = {0};
		int			count[4] = {0},
					depth = 0;

		for (int i = n - 1; i >= 0; i--)
		{
			if ((mask & (1U << i)) == 0)
				continue;
			sift_seg_read_plan_add(&plan, &segs[i]);
			for (uint32 sb = segs[i].sb_lo; sb <= segs[i].sb_hi; sb++)
			{
				count[sb]++;
				depth = Max(depth, count[sb]);
			}
			SIFT_CHECKF(plan.depth == depth, "expected overlap depth %d, got %d (set %u, input %d)", depth, plan.depth, mask, i);
		}
	}
}

static void
check_pack_doc_huge(void *arg)
{
	/* Each term adds PACK_TERM (6) + 255 = 261 bytes; pick nterms so packed size > MaxAllocSize */
	uint32		nterms = (uint32) (MaxAllocSize / (PACK_TERM + 255)) + 16;
	Size		tbytes = (Size) nterms * 255;
	DocPacker	pk = {palloc(1024), 1024};
	SiftWbufDoc d = {0};
	uint8	   *lens = MemoryContextAllocHuge(CurrentMemoryContext, nterms);
	uint8	   *tfs = MemoryContextAllocHuge(CurrentMemoryContext, nterms);
	uint32	   *hashes = MemoryContextAllocHuge(CurrentMemoryContext, (Size) nterms * sizeof(uint32));
	char	   *terms = MemoryContextAllocHuge(CurrentMemoryContext, tbytes);
	bytea	   *packed;
	Size		expect = (VARHDRSZ + 8 + 4 + 2 + 4) + (Size) nterms * PACK_TERM + tbytes;

	memset(lens, 255, nterms);
	memset(tfs, 1, nterms);
	memset(hashes, 0x5A, (Size) nterms * sizeof(uint32));
	memset(terms, 'a', tbytes);
	ItemPointerSet(&d.tid, 1, 1);
	d.dl = 100;
	d.nterms = nterms;
	d.len = lens;
	d.tf = tfs;
	d.hash = hashes;
	d.terms = terms;

	packed = pack_doc(&pk, &d, 7, true);
	SIFT_CHECKF(packed != NULL, "pack_doc returned NULL");
	SIFT_CHECKF(pk.cap >= expect, "pk.cap %zu < expected %zu", pk.cap, expect);
	SIFT_CHECKF(expect > MaxAllocSize, "expected size %zu > MaxAllocSize", expect);
	SIFT_CHECKF(((const char *) packed)[expect - 1] == 'a', "last term byte mismatch");
	pfree(pk.buf);
	pfree(terms);
	pfree(hashes);
	pfree(tfs);
	pfree(lens);
}

static void
check_asymmetric_and_pressure(void *arg)
{
	SiftMergePolicy pol = {.tier_base = 10,.fanin = 4,.max_merge_bytes = 100};
	SiftSegEntry out[40];
	int			n;

	/* 60% + 20% = 80% <= 100%: feasible asymmetric merge under force */
	{
		SiftDirSnapshot *snap = palloc0(sizeof(SiftDirSnapshot) + 2 * sizeof(SiftSegEntry));

		snap->nsegs = 2;
		snap->segs[0] = (SiftSegEntry) {.kind = SIFT_SEG_IMMUTABLE,.gen = 1,.bytes = 60};
		snap->segs[1] = (SiftSegEntry) {.kind = SIFT_SEG_IMMUTABLE,.gen = 2,.bytes = 20};
		SIFT_CHECKF(sift_merge_irreducible(snap, 100) == 0, "60+20 should have 0 irreducible");
		n = sift_merge_pick(NULL, &pol, snap, true, out);
		SIFT_CHECKF(n == 2, "expected 60+20 asymmetric force merge to pick 2, got %d", n);
		pfree(snap);
	}

	/* 32 x 60% + 1 x 20% = 33 entries (> SIFT_MERGE_ENTRIES(4) = 32): all entries count toward pressure, picks 20% + 60% */
	{
		SiftDirSnapshot *snap = palloc0(sizeof(SiftDirSnapshot) + 33 * sizeof(SiftSegEntry));

		snap->nsegs = 33;
		for (int i = 0; i < 32; i++)
			snap->segs[i] = (SiftSegEntry) {.kind = SIFT_SEG_IMMUTABLE,.gen = i + 1,.bytes = 60};
		snap->segs[32] = (SiftSegEntry) {.kind = SIFT_SEG_IMMUTABLE,.gen = 33,.bytes = 20};
		SIFT_CHECKF(sift_merge_irreducible(snap, 100) == 0, "all 60%% pair with 20%%");
		n = sift_merge_pick(NULL, &pol, snap, false, out);
		SIFT_CHECKF(n == 2 && out[0].bytes == 20 && out[1].bytes == 60, "expected pressure asymmetric pick 20+60, got n=%d", n);
		pfree(snap);
	}

	/* 33 x 60%: all irreducible, pick returns 0 */
	{
		SiftDirSnapshot *snap = palloc0(sizeof(SiftDirSnapshot) + 33 * sizeof(SiftSegEntry));

		snap->nsegs = 33;
		for (int i = 0; i < 33; i++)
			snap->segs[i] = (SiftSegEntry) {.kind = SIFT_SEG_IMMUTABLE,.gen = i + 1,.bytes = 60};
		SIFT_CHECKF(sift_merge_irreducible(snap, 100) == 33, "expected 33 irreducible, got %d", sift_merge_irreducible(snap, 100));
		n = sift_merge_pick(NULL, &pol, snap, false, out);
		SIFT_CHECKF(n == 0, "expected 0 picked when all irreducible, got %d", n);
		pfree(snap);
	}
}

static void
check_admission_workers_and_stream(void)
{
	SiftSegEntry segs[8] = {0};
	SiftSegReadPlan full = {0},
				pair = {0};
	Size		lo = 0,
				hi = (Size) 64 * 1024 * 1024,
				full_min,
				pair_min,
				saved = reader_budget;
	int			workers = -1,
				admitted;
	bool		stream = false;

	for (int i = 0; i < 8; i++)
	{
		segs[i] = (SiftSegEntry) {.kind = SIFT_SEG_IMMUTABLE,.gen = i + 1,.bytes = 4096,.sb_lo = 0,.sb_hi = 1};
		sift_seg_read_plan_add(&full, &segs[i]);
		if (i < 2)
			sift_seg_read_plan_add(&pair, &segs[i]);
	}
	while (lo + 1 < hi)
	{
		Size		mid = lo + (hi - lo) / 2;

		if (sift_seg_read_plan_fits(&full, mid))
			hi = mid;
		else
			lo = mid;
	}
	full_min = hi;
	lo = 0;
	hi = full_min;
	while (lo + 1 < hi)
	{
		Size		mid = lo + (hi - lo) / 2;

		if (sift_seg_read_plan_fits(&pair, mid))
			hi = mid;
		else
			lo = mid;
	}
	pair_min = hi;

	/* Budget fits 8 with 1 process (0 workers) but not with 3 processes (2 workers): reduces workers before fan-in */
	reader_budget = full_min;
	admitted = sift_seg_read_plan_admit(segs, 8, 2, merge_budget_for, &workers, &stream);
	SIFT_CHECKF(admitted == 8 && workers == 0 && !stream, "expected workers reduced to 0 keeping fanin 8, got n=%d w=%d stream=%d", admitted, workers, stream);

	/* Budget fits 8 with 2 processes (1 worker) but not 3 processes (2 workers): reduces workers to 1 keeping fan-in 8 */
	reader_budget = full_min * 2;
	admitted = sift_seg_read_plan_admit(segs, 8, 2, merge_budget_for, &workers, &stream);
	SIFT_CHECKF(admitted == 8 && workers == 1 && !stream, "expected workers reduced to 1 keeping fanin 8, got n=%d w=%d stream=%d", admitted, workers, stream);

	/* Budget below pair_min: enforces admission on pairs by requesting streaming */
	reader_budget = pair_min - 1;
	admitted = sift_seg_read_plan_admit(segs, 2, 2, merge_budget_for, &workers, &stream);
	SIFT_CHECKF(admitted == 2 && workers == 0 && stream, "expected oversized pair to stream, got n=%d w=%d stream=%d", admitted, workers, stream);

	reader_budget = saved;
}

int
main(void)
{
	check_merge_overlap();
	SIFT_CHECKF(pgshim_try(check_merge_sequence, NULL), "merge sequence test failed: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(check_asymmetric_and_pressure, NULL), "asymmetric/pressure test failed: %s", pgshim_errmsg);
	pgshim_reset();
	check_admission_workers_and_stream();
	SIFT_CHECKF(pgshim_try(check_pack_doc_huge, NULL), "pack_doc huge test failed: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(check_merge_busy, NULL), "merge claims test failed: %s", pgshim_errmsg);
	pgshim_reset();
	check_reader_pair();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void lock_meta(void) { pgshim_unreached("lock_meta"); }
void runs_merge_readers(void) { pgshim_unreached("runs_merge_readers"); }
int sift_analyze_stem_en(char *w, int len) { pgshim_unreached("sift_analyze_stem_en"); }
void sift_analyze_validate_fields(const char *names) { pgshim_unreached("sift_analyze_validate_fields"); }
void sift_analyzer_config_with_fields(const SiftOptions *opts, const char *fields, SiftAnalyzerConfig *cfg) { pgshim_unreached("sift_analyzer_config_with_fields"); }
SiftAttrSrc * sift_attr_src(SiftWriteTarget *wt, MemoryContext mcxt) { pgshim_unreached("sift_attr_src"); }
const char * sift_blob_check(const uint8_t *blob, size_t len) { pgshim_unreached("sift_blob_check"); }
void sift_bm25_doc_keys(Relation index, SiftDocKeys *keys, MemoryContext cx) { pgshim_unreached("sift_bm25_doc_keys"); }
bool sift_bm25_row_terms(SiftAnalyzer *an, SiftDocKeys *keys, const Datum *values, const bool *isnull, SiftTermFreq **terms, int *nterms, uint32 *dl, int *len) { pgshim_unreached("sift_bm25_row_terms"); }
int sift_bm25_unique_terms(SiftAnalyzer *an, const SiftTermFreq *terms, int nterms, uint64 key, uint32 *dl, SiftTermFreq **out) { pgshim_unreached("sift_bm25_unique_terms"); }
void sift_damage_caught(void) { pgshim_unreached("sift_damage_caught"); }
void sift_dir_part_inherit(const uint64 *old, int nold, const SiftSegEntry *neu, int nneu) { pgshim_unreached("sift_dir_part_inherit"); }
void sift_dir_part_replace(const uint64 *old, int nold, const SiftSegEntry *neu, int nneu, const uint8 (*lo)[40]) { pgshim_unreached("sift_dir_part_replace"); }
void sift_dir_publish(Relation index, const SiftDirChange *chg, SiftWriteTarget *wt) { pgshim_unreached("sift_dir_publish"); }
bool sift_docdir_get(SiftSegment *seg, uint32 nsb, SiftDocSBRef **dir, uint64 **rank_base, void **handle) { pgshim_unreached("sift_docdir_get"); }
void sift_docdir_ready(void *handle) { pgshim_unreached("sift_docdir_ready"); }
void sift_extend_zeroed_to(void) { pgshim_unreached("sift_extend_zeroed_to"); }
void sift_f2_pace_pages(uint64 npages) { pgshim_unreached("sift_f2_pace_pages"); }
void sift_freelist_walk(Relation index, Buffer metabuf, SiftFreeListVisit visit, void *arg) { pgshim_unreached("sift_freelist_walk"); }
void sift_horizon(void) { pgshim_unreached("sift_horizon"); }
void sift_live2_dirty(void) { pgshim_unreached("sift_live2_dirty"); }
void sift_live2_header(void) { pgshim_unreached("sift_live2_header"); }
void sift_live2_region(void) { pgshim_unreached("sift_live2_region"); }
void sift_live2_bounds_header(void) { pgshim_unreached("sift_live2_bounds_header"); }
void sift_live2_bounds_read(void) { pgshim_unreached("sift_live2_bounds_read"); }
void sift_live2_set_bounds(void) { pgshim_unreached("sift_live2_set_bounds"); }
void sift_live_copy(void) { pgshim_unreached("sift_live_copy"); }
void sift_live_dirty(void) { pgshim_unreached("sift_live_dirty"); }
void sift_live_ndead(void) { pgshim_unreached("sift_live_ndead"); }
void sift_log_maint(Relation index, const char *what, TimestampTz start, int64 docs, int64 bytes) { pgshim_unreached("sift_log_maint"); }
void sift_log_pages(Relation index, Buffer *bufs, Page *srcs, int n) { pgshim_unreached("sift_log_pages"); }
bool sift_maint_async_enabled(void) { pgshim_unreached("sift_maint_async_enabled"); }
void sift_maint_dispatch(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintMode mode, Oid skip) { pgshim_unreached("sift_maint_dispatch"); }
SiftMaintEnq sift_maint_enqueue(SiftMaintShmem *m, const SiftMaintHost *host, const SiftMaintReq *req) { pgshim_unreached("sift_maint_enqueue"); }
bool sift_maint_launcher_preloaded(void) { pgshim_unreached("sift_maint_launcher_preloaded"); }
SiftMaintShmem * sift_maint_table(void) { pgshim_unreached("sift_maint_table"); }
int sift_merge_ranges(Relation index, SiftWriteTarget *wt, const SiftSegEntry *in, int n, const SiftScoreRef *ref, SiftSegEntry *neu) { pgshim_unreached("sift_merge_ranges"); }
void sift_meta_update(Relation index, SiftMetaMutator fn, void *arg) { pgshim_unreached("sift_meta_update"); }
void sift_page_init(Page page, SiftPageType type, uint64 gen) { pgshim_unreached("sift_page_init"); }
void sift_posblk_open(void) { pgshim_unreached("sift_posblk_open"); }
void sift_posblk_record(void) { pgshim_unreached("sift_posblk_record"); }
void sift_progress_step(void) { pgshim_unreached("sift_progress_step"); }
void sift_quarantine_stopped(void) { pgshim_unreached("sift_quarantine_stopped"); }
void sift_run_in_subxact(void) { pgshim_unreached("sift_run_in_subxact"); }
void sift_seg_read_header(void) { pgshim_unreached("sift_seg_read_header"); }
bool sift_segcache_can_keep(Size size) { pgshim_unreached("sift_segcache_can_keep"); }
bool sift_segcache_get(const SiftStreamReader *sr, int kind, uint64 id, Size size, MemoryContext mcxt, void **obj, void **handle) { pgshim_unreached("sift_segcache_get"); }
void sift_segcache_ready(void *handle) { pgshim_unreached("sift_segcache_ready"); }
void sift_segw_attrs(SiftSegmentWriter *w, const SiftAttrSrc *src) { pgshim_unreached("sift_segw_attrs"); }
SiftSegmentWriter * sift_segw_begin(SiftWriteTarget *wt, uint64 gen, const SiftScoreRef *ref, MemoryContext mcxt, bool positions, Size budget) { pgshim_unreached("sift_segw_begin"); }
void sift_segw_captured_attrs(SiftSegmentWriter *w, uint16 layout) { pgshim_unreached("sift_segw_captured_attrs"); }
void sift_segw_fields(SiftSegmentWriter *w, int nfields) { pgshim_unreached("sift_segw_fields"); }
void sift_segw_finish(SiftSegmentWriter *w, SiftSegEntry *entry) { pgshim_unreached("sift_segw_finish"); }
void sift_segw_spool(SiftSegmentWriter *w, Size term_bytes) { pgshim_unreached("sift_segw_spool"); }
void sift_segw_track(SiftSegmentWriter *w, SiftWriteProgress progress, void *arg) { pgshim_unreached("sift_segw_track"); }
void sift_segw_use_arena(SiftSegmentWriter *w, SiftSpoolArena *arena) { pgshim_unreached("sift_segw_use_arena"); }
const void * sift_sr_get(SiftStreamReader *sr, uint64 off, size_t len, void *scratch) { pgshim_unreached("sift_sr_get"); }
void sift_sr_init(SiftStreamReader *sr, Relation index, const SiftExtent *extents, int nextents, uint64 gen) { pgshim_unreached("sift_sr_init"); }
void sift_sr_release(SiftStreamReader *sr) { pgshim_unreached("sift_sr_release"); }
void sift_sr_unlock(SiftStreamReader *sr) { pgshim_unreached("sift_sr_unlock"); }
SiftExtent * sift_store_immutable_extents(Relation index, const SiftSegEntry *s, int *nextents) { pgshim_unreached("sift_store_immutable_extents"); }
uint64 sift_store_new_gen(Relation index) { pgshim_unreached("sift_store_new_gen"); }
void sift_subxact_must_rethrow(void) { pgshim_unreached("sift_subxact_must_rethrow"); }
void sift_subxact_rethrow(void) { pgshim_unreached("sift_subxact_rethrow"); }
bool sift_tbl_is_table(Relation rel) { pgshim_unreached("sift_tbl_is_table"); }
const SiftTableFormatOps * sift_tbl_ops(Relation rel) { pgshim_unreached("sift_tbl_ops"); }
BlockNumber sift_vis_nblocks(Relation heap) { pgshim_unreached("sift_vis_nblocks"); }
void sift_wal_snapshot_conflict(void) { pgshim_unreached("sift_wal_snapshot_conflict"); }
bool sift_worker_in_queue(void) { pgshim_unreached("sift_worker_in_queue"); }
bool sift_worker_paced(void) { pgshim_unreached("sift_worker_paced"); }
void store_update(void) { pgshim_unreached("store_update"); }
