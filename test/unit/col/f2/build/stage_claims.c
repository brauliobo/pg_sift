/*
 * test/unit/col/f2/build/stage_claims.c - col/f2/build/stage.c and stage_merge.c: partitions merge bucket by bucket, the heaviest bucket and in it
 * the heaviest partition first, so the spill files of the scan leave sooner than when the heaviest partitions go first wherever they are; a merge
 * opens every slice at once (no reduce pass) when their cursors fit the budget, past the 512 a pass once took, and its own spill handles stay under
 * PostgreSQL's descriptors. A slice keeps the bytes its chunks decode to, so the cursors a pass opens over compressible slices fit the budget, and
 * the cursors of a reduce pass beyond its own handles read their shared spill file interleaved. A full RAM pool evicts its largest partition
 * until the freed bytes cover the slice that needs them.
 */
#include "postgres.h"

#include <fcntl.h>

#include "storage/fd.h"

#include "col/f2/build/stage_int.h"
#include "core/progress.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

#define NPARTS	12
#define NBUCK	4
#define NCOLS	8
#define NSLICES 96

static const SiftCellKind kinds[NCOLS] = {SIFT_CELL_INT, SIFT_CELL_INT, SIFT_CELL_INT, SIFT_CELL_INT, SIFT_CELL_INT, SIFT_CELL_INT, SIFT_CELL_INT, SIFT_CELL_INT};
static const uint16 sort_cols[1] = {0};
static const bool no_groups[NCOLS] = {0};
static int	spill_events;

void
sift_progress_spill(bool spilling)
{
	SIFT_CHECK(spilling == (spill_events % 2 == 0));
	spill_events++;
}

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, 0, 8192, 8192);
}

void
sift_mem_release_os(Size bytes)
{
}

MemoryContext
GetMemoryChunkContext(void *pointer)
{
	return CurrentMemoryContext;
}

Size
MemoryContextMemAllocated(MemoryContext context, bool recurse)
{
	return 0;
}

static SiftF2Rel rel = {.ncols = NCOLS,.kinds = (SiftCellKind *) kinds,.spec = {.ncols = NCOLS,.kinds = kinds,.nsort = 1,.sort_cols = sort_cols}};

/* A serial stage of NPARTS partitions over NBUCK buckets, one staged slice of weight[p] compressed bytes in each */
static SiftF2Stage *
serial_stage(const uint32 *weight)
{
	SiftF2Stage *st = palloc0(sizeof(SiftF2Stage));

	st->nparts = NPARTS;
	st->nbuckets = NBUCK;
	st->heads = palloc0(NPARTS * sizeof(StageHead));
	for (int p = 0; p < NPARTS; p++)
		st->heads[p].weight = weight[p];
	return st;
}

/* The bytes of spill files held, summed over the merges of an order: a bucket's files go once its last partition merged */
static uint64
held_bytes(const uint32 *order, const uint32 *weight)
{
	uint64		bucket[NBUCK] = {0};
	uint32		rem[NBUCK] = {0};
	uint64		live = 0;
	uint64		area = 0;

	for (int p = 0; p < NPARTS; p++)
	{
		bucket[p % NBUCK] += weight[p];
		rem[p % NBUCK]++;
		live += weight[p];
	}
	for (int i = 0; i < NPARTS; i++)
	{
		area += live;
		if (--rem[order[i] % NBUCK] == 0)
			live -= bucket[order[i] % NBUCK];
	}
	return area;
}

static void
test_claim_order(void)
{
	static const uint32 weight[NPARTS] = {1, 10, 2, 30, 5, 4, 3, 7, 8, 6, 9, 11};
	static const uint32 want[NPARTS] = {3, 11, 7, 1, 9, 5, 8, 4, 0, 10, 6, 2};
	SiftF2Stage *st = serial_stage(weight);
	uint32		order[NPARTS];
	uint32		rem[SIFT_STAGE_DIRECT_BUCKETS];
	uint32		heaviest_first[NPARTS];

	sift_f2_stage_claim_order(st, order, rem);
	for (int i = 0; i < NPARTS; i++)
		SIFT_CHECKF(order[i] == want[i], "claim %d is partition %u (want %u)", i, order[i], want[i]);
	for (int b = 0; b < SIFT_STAGE_DIRECT_BUCKETS; b++)
		SIFT_CHECKF(rem[b] == (b < NBUCK ? NPARTS / NBUCK : 0), "bucket %d has %u partitions", b, rem[b]);
	for (int i = 0; i < NPARTS; i++)
		heaviest_first[i] = (uint32) i;
	for (int i = 0; i < NPARTS; i++)
		for (int j = i + 1; j < NPARTS; j++)
			if (weight[heaviest_first[j]] > weight[heaviest_first[i]])
			{
				uint32		t = heaviest_first[i];

				heaviest_first[i] = heaviest_first[j];
				heaviest_first[j] = t;
			}
	SIFT_CHECKF(held_bytes(order, weight) < held_bytes(heaviest_first, weight) * 3 / 4, "bucket order holds %" PRIu64 " byte-merges, heaviest first %" PRIu64,
				held_bytes(order, weight), held_bytes(heaviest_first, weight));
	pgshim_reset();
}

static void
test_merge_fanin(void)
{
	SiftF2Stage st = {.f = &rel,.budget = (Size) 1 << 20};
	SiftF2StageSlice *s = palloc0(5000 * sizeof(SiftF2StageSlice));

	for (int i = 0; i < 5000; i++)
		s[i] = (SiftF2StageSlice) {.raw_len = 1000,.nrows = 10,.in_spill = true};
	SIFT_CHECKF(sift_f2_stage_merge_fanin(&st, s, 5000, true) == 42, "1 MB merges 42 cursors of 24 kB");
	for (int i = 0; i < 5000; i++)
		s[i] = (SiftF2StageSlice) {.raw_len = 8192,.nrows = 100,.in_spill = true};
	st.budget = (Size) 64 << 20;
	SIFT_CHECKF(sift_f2_stage_merge_fanin(&st, s, 1000, true) == 1000, "1000 slices of 100 rows merge in one pass at 64 MB");
	SIFT_CHECKF(sift_f2_stage_merge_fanin(&st, s, 5000, true) == 1455, "5000 slices of 100 rows merge 1455 at a time at 64 MB");
	for (int i = 0; i < 5000; i++)
		s[i] = (SiftF2StageSlice) {.raw_len = 1 << 20,.nrows = SIFT_STAGE_CHUNK_ROWS,.in_spill = true};
	st.budget = (Size) 512 << 20;
	SIFT_CHECKF(sift_f2_stage_merge_fanin(&st, s, 5000, true) == 209, "512 MB merges 209 cursors of 8192-row 256 kB chunks of 8 columns");
	st.budget = 128 * 1024;
	for (int i = 0; i < 5000; i++)
		s[i].raw_len = 132000;
	SIFT_CHECK(sift_f2_stage_merge_fanin(&st, s, 4368, true) == 16);
	SIFT_CHECK(sift_f2_stage_merge_fanin(&st, s, 4368, false) == SIFT_STAGE_FANIN_CAP);
	SIFT_CHECK(sift_f2_stage_merge_fanin(&st, s, 9, true) == 9);
	pgshim_reset();
}

/* A parallel direct-spill stage of one partition whose slices go to the spill file of worker 0 */
static SiftF2Stage *
spill_stage(Size budget)
{
	SiftF2Stage *st = palloc0(sizeof(SiftF2Stage));

	*st = (SiftF2Stage) {
		.f = &rel,.nparts = 1,.budget = budget,.parallel = true,.direct_spill = true,.keys_cover_order = true,.nparticipants = 1,
		.fileset = palloc0(sizeof(SharedFileSet)),.cx = CurrentMemoryContext,.nbuckets = 1
	};
	st->spill_buckets = palloc0(sizeof(BufFile *));
	st->heads = palloc0(sizeof(StageHead));
	initStringInfo(&st->slice_buf);
	return st;
}

/* Slice j holds the rows j, j + nslices, ...: past the key, wide values of four repeating ones, so its chunks compress well over 4 to 1 */
static void
flush_slices(SiftF2Stage *st, int nslices, int nrows, SiftF2StageSlice *slices)
{
	StageSliceIter it = {0};

	for (int j = 0; j < nslices; j++)
	{
		SiftRowBuf *rb = sift_rowbuf_new(&rel.spec);

		for (int r = 0; r < nrows; r++)
		{
			int64		v = (int64) r * nslices + j;
			uint64		be = pg_hton64((uint64) v);
			uint8		key[SIFT_BOUND_BYTES] = {0};
			SiftCell	cells[NCOLS] = {{.i = v}};

			for (int c = 1; c < NCOLS; c++)
				cells[c].i = (int64) ((r + c) % 4) << 52;
			memcpy(key, &be, sizeof(be));
			sift_rowbuf_add(rb, (uint64) v + 1, FrozenTransactionId, 0, InvalidSubTransactionId, key, cells, NULL);
		}
		sift_f2_stage_flush_work(st, rb, NULL, 0);
		sift_rowbuf_free(rb);
	}
	BufFileClose(st->spill_buckets[0]);
	st->spill_buckets[0] = NULL;
	SIFT_CHECK(st->heads[0].spilled == nslices && st->heads[0].resident == 0);
	for (int i = 0; i < nslices; i++)
		slices[i] = *sift_stage_next(st, &it);
	SIFT_CHECK(sift_stage_next(st, &it) == NULL);
}

static BufFile *
open_spill(SiftF2Stage *st)
{
	char		name[32];

	sift_stage_spill_bucket_name(name, sizeof(name), 0, 0);
	return BufFileOpenFileSet(&st->fileset->fs, name, O_RDONLY, false);
}

static StageSliceCursor *
open_cursor(SiftF2Stage *st, const SiftF2StageSlice *s, const StageReduce *rd, StringInfo comp)
{
	bool		own = s->worker_id != UINT32_MAX;

	return sift_f2_stage_cursor_open(CurrentMemoryContext, s, &rel.spec, no_groups, SIFT_STAGE_CURSOR_READAHEAD, NULL,
									 own ? open_spill(st) : rd->files[s->bucket_id], own, comp);
}

static void
test_compressible_fanin_fits_budget(void)
{
	SiftF2Stage *st = spill_stage((Size) 40 << 20);
	SiftF2StageSlice slices[NSLICES];
	StageSliceCursor *cur[NSLICES];
	StringInfoData comp;
	int			fanin;
	size_t		base;
	size_t		at_fanin = 0;

	flush_slices(st, NSLICES, SIFT_STAGE_CHUNK_ROWS, slices);
	for (int i = 0; i < NSLICES; i++)
	{
		const SiftF2StageSlice *s = &slices[i];
		StageSliceHdr shdr;
		uint64		raw = 0;
		BufFile    *f = open_spill(st);

		BufFileSeek(f, s->fileno, s->offset, SEEK_SET);
		BufFileReadExact(f, &shdr, sizeof(shdr));
		for (uint32 c = 0; c < shdr.nchunks; c++)
		{
			StageChunkHdr chdr;

			BufFileReadExact(f, &chdr, sizeof(chdr));
			raw += chdr.raw_len;
		}
		BufFileClose(f);
		SIFT_CHECKF(s->raw_len == raw && raw > (uint64) s->comp_len * 4, "slice %d keeps %u raw bytes of %u compressed (chunks decode to %" PRIu64 ")",
					i, s->raw_len, s->comp_len, raw);
	}
	fanin = sift_f2_stage_merge_fanin(st, slices, NSLICES, true);
	SIFT_CHECKF(fanin >= 16 && fanin < NSLICES, "40 MB merges %d of %d compressible slices", fanin, NSLICES);
	initStringInfo(&comp);
	base = pgshim_live_bytes();
	for (int i = 0; i < NSLICES; i++)
	{
		cur[i] = open_cursor(st, &slices[i], NULL, &comp);
		if (i + 1 == fanin)
			at_fanin = pgshim_live_bytes() - base;
	}
	SIFT_CHECKF(at_fanin <= st->budget, "%d cursors hold %zu bytes, over the budget %zu", fanin, at_fanin, st->budget);
	SIFT_CHECKF(pgshim_live_bytes() - base > st->budget, "all %d cursors hold %zu bytes: the budget would not need a reduce pass", NSLICES,
				pgshim_live_bytes() - base);
	for (int i = 0; i < NSLICES; i++)
		sift_f2_stage_cursor_close(cur[i]);
	BufFileDeleteFileSet(&st->fileset->fs, "f2_b00_w00", false);
	pgshim_reset();
}

/* Past own_fds the cursors of a batch read one shared handle of the spill file in turn: every row comes back once, in key order */
static void
test_reduce_shares_spill_handles(void)
{
	SiftF2Stage *st = spill_stage((Size) 40 << 20);
	SiftF2StageSlice slices[NSLICES];
	StageReduce rd = {0};
	StringInfoData comp;
	uint64		rows = 0;
	uint64		sum = 0;
	int			k;

	max_safe_fds = 20;
	flush_slices(st, NSLICES, SIFT_STAGE_CHUNK_ROWS, slices);
	SIFT_CHECK(sift_f2_stage_own_fds(st->budget, 60) == 10);
	k = sift_f2_stage_reduce(st, CurrentMemoryContext, slices, NSLICES, 60, no_groups, &rd);
	SIFT_CHECKF(k <= sift_f2_stage_merge_fanin(st, slices, k, true) && k < 16, "the reduce passes leave %d slices: the fan-in narrows to the cursors of the merged slices", k);
	initStringInfo(&comp);
	for (int i = 0; i < k; i++)
	{
		StageSliceCursor *cur = open_cursor(st, &slices[i], &rd, &comp);
		int64		prev = -1;
		uint64		n = 0;

		for (; !cur->done; (void) sift_f2_stage_cursor_advance(cur))
		{
			int64		v = cur->cols[0].i[cur->row];

			SIFT_CHECKF(v > prev, "slice %d row %" PRIu64 " holds %" PRId64 " after %" PRId64, i, n, v, prev);
			prev = v;
			sum += (uint64) v;
			n++;
		}
		SIFT_CHECKF(slices[i].nrows == n, "slice %d keeps %u rows, reads %" PRIu64, i, slices[i].nrows, n);
		rows += n;
		sift_f2_stage_cursor_close(cur);
	}
	SIFT_CHECKF(rows == (uint64) NSLICES * SIFT_STAGE_CHUNK_ROWS, "%" PRIu64 " rows come back", rows);
	SIFT_CHECK(sum == rows * (rows - 1) / 2);
	for (int r = 0; r < 2; r++)
		BufFileClose(rd.files[r]);
	BufFileDeleteFileSet(&st->fileset->fs, "f2_b00_w00", false);
	max_safe_fds = 1000;
	pgshim_reset();
}

/*
 * A fixed fan-in over exact multiples and remainders of one: the passes leave the slices the reduce schedule names, each in the reduce slot it names
 * ('w' for a slice carried untouched from the spill file), a slot's slices start at distinct offsets before its end, and every key comes back
 * once, in order, with its slice's count. 10/2, 19/2 and 30/3 carry a reduce slice into the slot the next pass writes: it must move first
 */
static void
test_reduce_fixed_fanin_schedule(void)
{
	static const struct
	{
		int			nslices;
		int			fanin;
		const char *slots;
	}			cases[] = {
		{16, 4, "0000"}, {17, 4, "100w"}, {64, 4, "1111"}, {65, 4, "011w"}, {9, 3, "000"}, {28, 3, "01w"}, {31, 3, "011"},
		{10, 2, "01"}, {19, 2, "10"}, {30, 3, "011"},
	};
	const int	rows_per = 15;

	for (int c = 0; c < lengthof(cases); c++)
	{
		const int	n = cases[c].nslices;
		SiftF2Stage *st = spill_stage((Size) 40 << 20);
		SiftF2StageSlice *slices = palloc((Size) n * sizeof(SiftF2StageSlice));
		StageReduce rd = {0};
		StringInfoData comp;
		uint64		rows = 0;
		uint64		sum = 0;
		int			k;

		flush_slices(st, n, rows_per, slices);
		k = sift_f2_stage_reduce(st, CurrentMemoryContext, slices, n, cases[c].fanin, no_groups, &rd);
		SIFT_CHECKF(k == (int) strlen(cases[c].slots), "%d slices at fan-in %d leave %d (want %zu)", n, cases[c].fanin, k, strlen(cases[c].slots));
		initStringInfo(&comp);
		for (int i = 0; i < k && i < (int) strlen(cases[c].slots); i++)
		{
			const SiftF2StageSlice *s = &slices[i];
			bool		carried = s->worker_id != UINT32_MAX;
			char		slot = carried ? 'w' : (char) ('0' + s->bucket_id);
			StageSliceCursor *cur;
			int64		prev = -1;
			uint64		got = 0;

			SIFT_CHECKF(slot == cases[c].slots[i], "%d/%d: slice %d lives in slot %c (want %c)", n, cases[c].fanin, i, slot, cases[c].slots[i]);
			if (!carried)
			{
				SIFT_CHECKF(s->fileno < rd.end_fileno[s->bucket_id] ||
							(s->fileno == rd.end_fileno[s->bucket_id] && s->offset < rd.end_offset[s->bucket_id]),
							"%d/%d: slice %d starts past the end of slot %u", n, cases[c].fanin, i, s->bucket_id);
				for (int j = 0; j < i; j++)
					SIFT_CHECKF(slices[j].worker_id != UINT32_MAX || slices[j].bucket_id != s->bucket_id || slices[j].fileno != s->fileno ||
								slices[j].offset != s->offset, "%d/%d: slices %d and %d alias one offset of slot %u", n, cases[c].fanin, j, i,
								s->bucket_id);
			}
			cur = open_cursor(st, s, &rd, &comp);
			for (; !cur->done; (void) sift_f2_stage_cursor_advance(cur))
			{
				int64		v = cur->cols[0].i[cur->row];

				SIFT_CHECKF(v > prev && v < (int64) n * rows_per, "%d/%d: slice %d holds %" PRId64 " after %" PRId64, n, cases[c].fanin, i, v, prev);
				prev = v;
				sum += (uint64) v;
				got++;
			}
			SIFT_CHECKF(s->nrows == got, "%d/%d: slice %d counts %u rows, reads %" PRIu64, n, cases[c].fanin, i, s->nrows, got);
			rows += got;
			sift_f2_stage_cursor_close(cur);
		}
		SIFT_CHECKF(rows == (uint64) n * rows_per && sum == rows * (rows - 1) / 2, "%d/%d: %" PRIu64 " rows of %d come back", n, cases[c].fanin,
					rows, n * rows_per);
		for (int r = 0; r < 2; r++)
			if (rd.files[r] != NULL)
				BufFileClose(rd.files[r]);
		BufFileDeleteFileSet(&st->fileset->fs, "f2_b00_w00", false);
		pgshim_reset();
	}
}

/* Many tiny slices narrow the fan-in after a pass that carried reduce slices: those move out of the slot the next pass writes */
static void
test_reduce_narrowing_fanin_moves_carried_slices(void)
{
	const int	nslices = 480;
	SiftF2Stage *st = spill_stage((Size) 2000 * 1024);
	SiftF2StageSlice *slices = palloc((Size) nslices * sizeof(SiftF2StageSlice));
	StageReduce rd = {0};
	uint64		rows = 0;
	int			k;

	flush_slices(st, nslices, 15, slices);
	k = sift_f2_stage_reduce(st, CurrentMemoryContext, slices, nslices, 20, no_groups, &rd);
	for (int i = 0; i < k; i++)
		rows += slices[i].nrows;
	SIFT_CHECKF(k <= sift_f2_stage_merge_fanin(st, slices, k, true) && rows == (uint64) nslices * 15, "%d slices keep %" PRIu64 " rows", k, rows);
	for (int r = 0; r < 2; r++)
		BufFileClose(rd.files[r]);
	BufFileDeleteFileSet(&st->fileset->fs, "f2_b00_w00", false);
	pgshim_reset();
}

static void
test_own_fds(void)
{
	max_safe_fds = 1000;
	SIFT_CHECK(sift_f2_stage_own_fds((Size) 1 << 30, 10) == 10);
	SIFT_CHECK(sift_f2_stage_own_fds((Size) 1 << 30, 4000) == 500);
	SIFT_CHECK(sift_f2_stage_own_fds(128 * 1024, 4000) == 16);
	max_safe_fds = 20;
	SIFT_CHECK(sift_f2_stage_own_fds((Size) 1 << 30, 4000) == 10);
	max_safe_fds = 1;
	SIFT_CHECK(sift_f2_stage_own_fds((Size) 1 << 30, 4000) == 1);
}

/* Stage the rows of keys [lo, lo + n), one slice in each partition they reach */
static void
stage_rows(SiftF2Stage *st, int64 lo, int n)
{
	SiftRowBuf *rb = sift_rowbuf_new(&rel.spec);

	for (int64 v = lo; v < lo + n; v++)
	{
		uint64		be = pg_hton64((uint64) v);
		uint8		key[SIFT_BOUND_BYTES] = {0};
		SiftCell	cells[NCOLS] = {{.i = v}};

		for (int c = 1; c < NCOLS; c++)
			cells[c].i = v * c;
		memcpy(key, &be, sizeof(be));
		sift_rowbuf_add(rb, (uint64) v + 1, FrozenTransactionId, 0, InvalidSubTransactionId, key, cells, NULL);
	}
	sift_f2_stage_flush_work(st, rb, NULL, 0);
	sift_rowbuf_free(rb);
}

/* A serial stage of three partitions split at keys 1000000 and 2000000, its RAM pool capped at pool_cap */
static SiftF2Stage *
pool_stage(Size pool_cap)
{
	static SiftF2BuildRange splits[3];
	SiftF2Stage *st = palloc0(sizeof(SiftF2Stage));

	for (int p = 0; p < 3; p++)
	{
		uint64		be = pg_hton64((uint64) p * 1000000);

		memset(splits[p].lo, 0, SIFT_BOUND_BYTES);
		memcpy(splits[p].lo, &be, sizeof(be));
	}
	*st = (SiftF2Stage) {
		.f = &rel,.nparts = 3,.splits = splits,.budget = (Size) 64 << 20,.pool_cap = pool_cap,.keys_cover_order = true,.nparticipants = 1,
		.cx = CurrentMemoryContext,.pool_cx = CurrentMemoryContext,.nbuckets = 1
	};
	st->spill_buckets = palloc0(sizeof(BufFile *));
	st->heads = palloc0(3 * sizeof(StageHead));
	initStringInfo(&st->slice_buf);
	return st;
}

/*
 * Four small slices of partition 0 and one larger of partition 1 fill the pool; a slice of partition 2 that needs more than one small slice
 * evicts the largest partition, 0, until the freed bytes cover all it needs, and partition 1 stays resident: evicting one slice at a time would
 * turn to partition 1 once 0 shrank below it.
 */
static void
test_eviction_frees_largest_until_room(void)
{
	SiftF2Stage *st = pool_stage((Size) 1 << 30);
	Size		after[5] = {0},
				one,
				two;

	for (int i = 0; i < 4; i++)
	{
		stage_rows(st, i * 200, 200);
		after[i + 1] = st->heads[0].resident;
	}
	stage_rows(st, 1000000, 700);
	one = st->heads[1].resident;
	stage_rows(st, 2000000, 300);
	two = st->heads[2].resident;
	SIFT_CHECKF(after[3] < one && one < after[4] && after[4] - after[3] < two && two <= after[4] - after[2],
				"partition 0 of %zu bytes after 3 slices and %zu after 4, partition 1 of %zu, a slice of %zu for partition 2", after[3], after[4], one, two);

	st = pool_stage(after[4] + one);
	for (int i = 0; i < 4; i++)
		stage_rows(st, i * 200, 200);
	stage_rows(st, 1000000, 700);
	SIFT_CHECKF(st->pool_used == after[4] + one && st->spilled_slices == 0, "the pool holds the five slices in %zu bytes", st->pool_used);
	stage_rows(st, 2000000, 300);
	SIFT_CHECKF(st->heads[0].spilled == 2 && st->heads[0].resident == after[2], "partition 0 spilled %u slices, keeps %zu bytes",
				st->heads[0].spilled, st->heads[0].resident);
	SIFT_CHECKF(st->heads[1].spilled == 0 && st->heads[1].resident == one, "partition 1 spilled %u slices", st->heads[1].spilled);
	SIFT_CHECKF(st->heads[2].spilled == 0 && st->heads[2].resident == two, "partition 2 staged in RAM, %u spilled", st->heads[2].spilled);
	BufFileClose(st->spill_buckets[0]);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	test_claim_order();
	test_merge_fanin();
	test_own_fds();
	test_compressible_fanin_fits_budget();
	test_reduce_shares_spill_handles();
	test_reduce_narrowing_fanin_moves_carried_slices();
	test_reduce_fixed_fanin_schedule();
	test_eviction_frees_largest_until_room();
	SIFT_CHECK(spill_events > 0 && spill_events % 2 == 0);
	printf("stage claims: bucket by bucket heaviest first, single-pass fan-in, own handles under max_safe_fds, decoded cursors in budget, shared handles\n");
	return sift_check_summary();
}
