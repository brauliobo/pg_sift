/*
 * test/unit/agg/par/group.c - single-text-key 64-bit row-count bound and 128-bit wide_sums in agg/par/group.c; a delivery to the leader's stream is whole or
 * nothing, so the overflow drain never hands a group over twice, and sift_radix_fits is an upper bound.
 */
#include "postgres.h"

#include "agg/par/group.c"
#include "agg/par/host.h"
#include "core/par/pool.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static void
noop_emit(void *arg, int worker, const SiftParGroupRow *row)
{
}

static bool
noop_fill(void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, SiftParGroupBatch *out, SiftErr *err)
{
	out->n = 0;
	return true;
}

static void
test_single_text_key_64bit_count(void)
{
	const SiftParGroupSpec sp = {.nk = 1,.strs = 1,.nsum = 0};
	const SiftParGroupHooks hooks = {.fill = noop_fill,.emit = noop_emit};
	const uint64 big_count = (UINT64CONST(1) << 32) + 5;
	SiftParArenas *ar = sift_par_arenas_create(CurrentMemoryContext, 2, 64 << 10, 1 << 20, 64 << 10);
	SiftErr		err = {0};
	SiftParGroup *g = sift_par_group_create(ar, &sp, false, (UINT64CONST(1) << 32) + 10, &hooks, &err);
	const char *key = "alpha";
	SiftParGroupRow row = {.count = big_count};
	SiftParGroupRow got = {0};
	SiftCompact *c;

	SIFT_CHECK(g != NULL);
	SIFT_CHECK(!g->proto.strm);
	c = &g->w[0].local;
	row.str[0] = (SiftStrRef) {(const uint8 *) key, (uint32) strlen(key)};
	SIFT_CHECK(pgk_add(c, &sp, &row, NULL));

	/* Verify the slot in c->tab holds the exact 64-bit count. */
	for (uint64 i = 0; i < c->cap; i++)
	{
		const uint64 *s = c->tab + i * c->sw;

		if (cmp_count(c, s) != 0)
		{
			pgk_slot_row(c, &sp, s, &got);
			break;
		}
	}
	SIFT_CHECKF(got.count == big_count, "got count %llu, want %llu", (unsigned long long) got.count, (unsigned long long) big_count);
	SIFT_CHECKF(got.str[0].len == strlen(key) && memcmp(got.str[0].p, key, got.str[0].len) == 0, "key mismatch");
	pgshim_reset();
}

static void
test_wide_sums_128bit_carry(void)
{
	const SiftParGroupSpec sp = {.nk = 1,.nsum = 2,.wide_sums = 1};
	const SiftParGroupHooks hooks = {.fill = noop_fill,.emit = noop_emit};
	SiftParArenas *ar = sift_par_arenas_create(CurrentMemoryContext, 2, 64 << 10, 1 << 20, 64 << 10);
	SiftErr		err = {0};
	SiftParGroup *g = sift_par_group_create(ar, &sp, false, UINT64_MAX, &hooks, &err);
	SiftCompact *c;
	const uint64 big = UINT64CONST(0x7000000000000000);
	SiftParGroupRow r = {.key = {42},.count = 1,.sum = {big, 0}};
	SiftParGroupRow got = {0};

	SIFT_CHECK(g != NULL);
	c = &g->w[0].local;
	for (int i = 0; i < 4; i++)
		SIFT_CHECK(pgk_add(c, &sp, &r, NULL));
	for (uint64 i = 0; i < c->cap; i++)
	{
		const uint64 *s = c->tab + i * c->sw;

		if (cmp_count(c, s) != 0)
		{
			pgk_slot_row(c, &sp, s, &got);
			break;
		}
	}
	SIFT_CHECKF(got.count == 4, "got count %llu, want 4", (unsigned long long) got.count);
	SIFT_CHECKF(got.sum[0] == (big * 4) && got.sum[1] == 1, "got=(%llx, %llx), want=(%llx, 1)",
				(unsigned long long) got.sum[0], (unsigned long long) got.sum[1], (unsigned long long) (big * 4));
	pgshim_reset();
}

static void
test_null_keys_and_minmax_semantics(void)
{
	/* Key 0: int, Key 1: text, Key 2: hidden key_nulls mask.
	 * Sums: [0]=COUNT(col), [1..2]=MIN(i64), [3..4]=MAX(i64), [5..6]=MIN(f64), [7..8]=MAX(f64). */
	const SiftParGroupSpec sp = {
		.nk = 3,
		.strs = (1u << 1),
		.nsum = 9,
		.min_i64 = (1u << 1),
		.max_i64 = (1u << 3),
		.min_f64 = (1u << 5),
		.max_f64 = (1u << 7),
		.str_nulls_last = true,
		.has_knulls = true,
	};
	const SiftParGroupHooks hooks = {.fill = noop_fill,.emit = noop_emit};
	SiftParArenas *ar = sift_par_arenas_create(CurrentMemoryContext, 2, 64 << 10, 1 << 20, 64 << 10);
	SiftErr		err = {0};
	SiftParGroup *g = sift_par_group_create(ar, &sp, false, UINT64_MAX, &hooks, &err);
	SiftCompact *c;
	const double f_neg = -2.5,
				f_pos = 7.25;
	uint64		b_neg,
				b_pos;
	SiftParGroupRow r = {0},
				got_null = {0},
				got_val = {0};
	int			nfound = 0;

	memcpy(&b_neg, &f_neg, sizeof(b_neg));
	memcpy(&b_pos, &f_pos, sizeof(b_pos));
	SIFT_CHECK(g != NULL);
	c = &g->w[0].local;

	/* Group A: (NULL int, NULL text) with 2 NULL-arg rows + 1 non-NULL row */
	r.count = 1;
	r.key[0] = 0;
	r.str[1] = (SiftStrRef) {NULL, SIFT_STR_NULL};
	r.key[2] = 1;				/* bit 0 set: key 0 is NULL */
	SIFT_CHECK(pgk_add(c, &sp, &r, NULL));
	r.sum[0] = 1;
	r.sum[1] = 1;
	r.sum[2] = (uint64) (int64) -15;
	r.sum[3] = 1;
	r.sum[4] = (uint64) (int64) -15;
	r.sum[5] = 1;
	r.sum[6] = b_pos;
	r.sum[7] = 1;
	r.sum[8] = b_pos;
	SIFT_CHECK(pgk_add(c, &sp, &r, NULL));
	r.sum[2] = (uint64) (int64) 40;
	r.sum[4] = (uint64) (int64) 40;
	r.sum[6] = b_neg;
	r.sum[8] = b_neg;
	SIFT_CHECK(pgk_add(c, &sp, &r, NULL));

	/* Group B: (0 int, "k" text) with only NULL aggregate inputs -> has_val stays 0 */
	memset(&r, 0, sizeof(r));
	r.count = 1;
	r.key[0] = 0;
	r.str[1] = (SiftStrRef) {(const uint8 *) "k", 1};
	r.key[2] = 0;
	SIFT_CHECK(pgk_add(c, &sp, &r, NULL));
	SIFT_CHECK(pgk_add(c, &sp, &r, NULL));

	for (uint64 i = 0; i < c->cap; i++)
	{
		const uint64 *s = c->tab + i * c->sw;
		SiftParGroupRow tmp = {0};

		if (cmp_count(c, s) == 0)
			continue;
		pgk_slot_row(c, &sp, s, &tmp);
		nfound++;
		if (tmp.key[2] == 1)
			got_null = tmp;
		else
			got_val = tmp;
	}
	SIFT_CHECKF(nfound == 2, "expected 2 groups (NULL vs 0), got %d", nfound);
	SIFT_CHECK(got_null.count == 3 && got_null.sum[0] == 2);
	SIFT_CHECK(got_null.str[1].len == SIFT_STR_NULL);
	SIFT_CHECK(got_null.sum[1] == 1 && (int64) got_null.sum[2] == -15);
	SIFT_CHECK(got_null.sum[3] == 1 && (int64) got_null.sum[4] == 40);
	SIFT_CHECK(got_null.sum[5] == 1 && got_null.sum[6] == b_neg);
	SIFT_CHECK(got_null.sum[7] == 1 && got_null.sum[8] == b_pos);
	SIFT_CHECK(got_val.count == 2 && got_val.sum[0] == 0);
	SIFT_CHECK(got_val.sum[1] == 0 && got_val.sum[3] == 0 && got_val.sum[5] == 0 && got_val.sum[7] == 0);
	/* Verify str_nulls_last ordering: non-NULL string sorts before SIFT_STR_NULL */
	SIFT_CHECK(pgk_cmp(&sp, (SiftParGroupKey) {got_val.key, got_val.str}, (SiftParGroupKey) {got_null.key, got_null.str}) < 0 || got_val.key[0] == got_null.key[0]);
	{
		SiftParGroupSpec sp_str = {.nk = 1,.strs = 1,.str_nulls_last = true};
		SiftParGroupRow a = {0},
					b = {0};

		a.str[0] = (SiftStrRef) {(const uint8 *) "z", 1};
		b.str[0] = (SiftStrRef) {NULL, SIFT_STR_NULL};
		SIFT_CHECK(pgk_cmp(&sp_str, (SiftParGroupKey) {a.key, a.str}, (SiftParGroupKey) {b.key, b.str}) < 0);
		SIFT_CHECK(pgk_cmp(&sp_str, (SiftParGroupKey) {b.key, b.str}, (SiftParGroupKey) {a.key, a.str}) > 0);
		SIFT_CHECK(pgk_cmp(&sp_str, (SiftParGroupKey) {b.key, b.str}, (SiftParGroupKey) {b.key, b.str}) == 0);
	}
	pgshim_reset();
}

/* Non-final int key with INT64_MAX (encoded as UINT64_MAX, knulls bit 0 = 0) vs NULL (UINT64_MAX, knulls bit 0 = 1):
 * pgk_cmp must compare key 0's null bit BEFORE advancing to key 1. */
static void
test_topk_int64_max_vs_null_nonfinal_key(void)
{
	const SiftParGroupSpec sp_last = {.nk = 3,.str_nulls_last = true,.has_knulls = true};
	const SiftParGroupSpec sp_first = {.nk = 3,.str_nulls_last = false,.has_knulls = true};
	SiftParGroupRow r_max = {.key = {UINT64_MAX, 1000, 0}};
	SiftParGroupRow r_null = {.key = {UINT64_MAX, 1, 1}};
	SiftParGroupRow r_null_hi = {.key = {UINT64_MAX, 2000, 1}};

	/* ASC NULLS LAST: (INT64_MAX, 1000) < (NULL, 1) < (NULL, 2000) */
	SIFT_CHECK(pgk_cmp(&sp_last, (SiftParGroupKey) {r_max.key, r_max.str}, (SiftParGroupKey) {r_null.key, r_null.str}) < 0);
	SIFT_CHECK(pgk_cmp(&sp_last, (SiftParGroupKey) {r_null.key, r_null.str}, (SiftParGroupKey) {r_max.key, r_max.str}) > 0);
	SIFT_CHECK(pgk_cmp(&sp_last, (SiftParGroupKey) {r_null.key, r_null.str}, (SiftParGroupKey) {r_null_hi.key, r_null_hi.str}) < 0);
	SIFT_CHECK(pgk_cmp(&sp_last, (SiftParGroupKey) {r_null.key, r_null.str}, (SiftParGroupKey) {r_null.key, r_null.str}) == 0);

	/* ASC NULLS FIRST: (NULL, 1) < (NULL, 2000) < (INT64_MAX, 1000) */
	SIFT_CHECK(pgk_cmp(&sp_first, (SiftParGroupKey) {r_null.key, r_null.str}, (SiftParGroupKey) {r_max.key, r_max.str}) < 0);
	SIFT_CHECK(pgk_cmp(&sp_first, (SiftParGroupKey) {r_max.key, r_max.str}, (SiftParGroupKey) {r_null.key, r_null.str}) > 0);
	SIFT_CHECK(pgk_cmp(&sp_first, (SiftParGroupKey) {r_null.key, r_null.str}, (SiftParGroupKey) {r_null_hi.key, r_null_hi.str}) < 0);
}

#define WHOLE_GROUPS	16384
#define WHOLE_ROOM		(16 << 10)

static uint64 emitted;

static void
count_emit(void *arg, int worker, const SiftParGroupRow *row)
{
	emitted += row->count;
}

#define WHOLE_SEED		1024

/* the groups of keys from..from+n in table tab, each also as a raw record when raw */
static void
whole_fill(SiftParGroup *g, SiftCompact *tab, uint64 from, uint64 n, bool raw)
{
	const SiftParGroupSpec *sp = &g->sp;

	SIFT_CHECK(tab_open(g, tab, &g->ar->w[0].work, n));
	for (uint64 k = from; k < from + n; k++)
	{
		const SiftParGroupRow r = {.key = {k},.count = 1};

		SIFT_CHECK(pgk_add(tab, sp, &r, NULL) && (!raw || pgk_put(tab, sp, &g->w[0].raw, false, &r)));
	}
}

/*
 * A partition whose groups the stream of the leader cannot all take writes none of them: the overflow drain hands each row over once, from its raw record, and none twice. With seed groups
 * delivered first, the streams of many partitions already end in a block, and the failed delivery takes back what it wrote after the end of each
 */
static void
deliver_whole_or_nothing(uint64 seed)
{
	const SiftParGroupSpec sp = {.nk = 1};
	const SiftParGroupHooks hooks = {.fill = noop_fill,.emit = count_emit};
	SiftParArenas *ar = sift_par_arenas_create(CurrentMemoryContext, 1, 64 << 10, 8 << 20, 8 << 20);
	SiftErr		err = {0};
	SiftParGroup *g = sift_par_group_create(ar, &sp, true, 1 << 20, &hooks, &err);
	SiftArena  *state = &ar->w[0].state;
	SiftRadixOut *fin;
	SiftCompact tab;
	const Walk	wk = {.g = g,.t = 0,.from = &tab};
	SiftArenaMark at;
	SiftRadixMark before;
	uint32		tails = 0,
				moved = 0;

	SIFT_CHECK(g != NULL);
	fin = &g->w[0].fin;
	if (seed > 0)
	{
		whole_fill(g, &tab, WHOLE_GROUPS, seed, false);
		SIFT_CHECK(deliver_table(&wk));
	}
	whole_fill(g, &tab, 0, WHOLE_GROUPS, true);
	SIFT_CHECK(sift_arena_alloc(state, state->cap - state->used - WHOLE_ROOM, 1) != NULL);
	at = sift_arena_mark(state);
	sift_radix_mark(fin, &before);
	SIFT_CHECK(!deliver_table(&wk));
	for (uint32 p = 0; p < SIFT_RADIX_PARTS; p++)
	{
		tails += before.tail[p] != NULL;
		moved += fin->st[p].tail != before.tail[p] || sift_radix_nrec(fin, p) != before.nrec[p] || fin->fill[p] != before.fill[p] ||
			(before.tail[p] != NULL && (before.tail[p]->used != before.used[p] || before.tail[p]->next != NULL));
	}
	SIFT_CHECKF(seed == 0 || tails > 1, "the seed left %u partitions ending in a block", tails);
	SIFT_CHECKF(moved == 0 && state->used == at, "a partial delivery moved %u partitions and left %zu bytes", moved, state->used - at);
	emitted = 0;
	group_overflow(g, NULL, 0);
	SIFT_CHECKF(emitted == WHOLE_GROUPS + seed, "the drain handed over %llu rows of %llu", (unsigned long long) emitted, (unsigned long long) (WHOLE_GROUPS + seed));
	pgshim_reset();
}

static void
test_deliver_whole_or_nothing(void)
{
	deliver_whole_or_nothing(0);
	deliver_whole_or_nothing(WHOLE_SEED);
}

/* The bound of sift_radix_fits holds whatever the records: the streams take what it says they hold */
static void
test_radix_fits_is_an_upper_bound(void)
{
	static SiftRadixOut out;
	SiftRadixOut *o = &out;
	SiftArena  *a = sift_arena_create(CurrentMemoryContext, 1 << 20);
	uint8		rec[200] = {0};

	for (uint32 len = 8; len <= sizeof(rec); len += 64)
	{
		uint64		bytes = 0;

		sift_arena_reset(a);
		sift_radix_init(o, a);
		while (sift_radix_fits(o, bytes + len))
			bytes += len;
		sift_radix_init(o, a);
		sift_arena_reset(a);
		for (uint64 put = 0; put < bytes; put += len)
			SIFT_CHECKF(sift_radix_put(o, (uint32) (put / len) % SIFT_RADIX_PARTS, rec, len), "a record of %u bytes past %llu that fit was refused", len, (unsigned long long) put);
	}
	pgshim_reset();
}

static void
test_full_width_radix(void)
{
	const SiftParGroupHooks hooks = {.fill = noop_fill,.emit = noop_emit};

	for (int mixed = 0; mixed <= 1; mixed++)
	{
		const SiftParGroupSpec sp = {.nk = SIFT_PAR_GROUP_KEY_WORDS,.has_knulls = true,
			.strs = (uint32) mixed << 31,.nsum = SIFT_PAR_GROUP_MAX_SUM,.wide_sums = UINT64CONST(1) << 62};
		SiftParArenas *ar = sift_par_arenas_create(CurrentMemoryContext, 1, 64 << 10, 8 << 20, 8 << 20);
		SiftErr		err = {0};
		SiftParGroup *g = sift_par_group_create(ar, &sp, true, 3, &hooks, &err);
		SiftParGroupRow row = {.count = 2};
		SiftParGroupRow got = {0};
		SiftCompact tab;
		uint32		part = 0;
		const uint64 nulls = UINT64CONST(1) << (31 - mixed);
		const uint8 *text = (const uint8 *) "a";

		SIFT_CHECK(g != NULL);
		SIFT_CHECK(g->proto.sw == 128);
		for (int j = 0; j < SIFT_PAR_GROUP_MAX_KEYS; j++)
			row.key[j] = j + 1;
		row.key[sp.nk - 1] = nulls;
		row.str[31] = (SiftStrRef) {text, 1};
		row.sum[0] = 5;
		row.sum[62] = UINT64_MAX;
		SIFT_CHECK(pgk_put(&g->proto, &sp, &g->w[0].raw, false, &row));
		row.sum[62] = 1;
		SIFT_CHECK(pgk_put(&g->proto, &sp, &g->w[0].pa, true, &row));
		while (part < SIFT_RADIX_PARTS && sift_radix_nrec(&g->w[0].raw, part) == 0)
			part++;
		SIFT_CHECK(part < SIFT_RADIX_PARTS);
		SIFT_CHECK(fold_partition(g, part, &tab, &ar->w[0].work));
		SIFT_CHECK(tab.count == 1);
		for (uint64 i = 0; i < tab.cap; i++)
		{
			const uint64 *slot = tab.tab + i * tab.sw;

			if (cmp_count(&tab, slot) > 0)
			{
				pgk_slot_row(&tab, &sp, slot, &got);
				break;
			}
		}
		SIFT_CHECK(got.count == 3 && got.key[sp.nk - 1] == nulls);
		SIFT_CHECK(got.sum[0] == 10 && got.sum[62] == 0 && got.sum[63] == 1);
		if (mixed)
			SIFT_CHECK(got.str[31].len == 1 && got.str[31].p[0] == text[0]);
		else
			SIFT_CHECK(got.key[31] == 32);
		pgshim_reset();
	}
}

static void
test_mixed_record_size_does_not_wrap(void)
{
	const SiftParGroupSpec sp = {.nk = 4,.strs = 15};
	SiftParGroupRow row = {0};
	SiftRadixOut out;
	SiftArena  *a = sift_arena_create(CurrentMemoryContext, 64 << 10);

	sift_radix_init(&out, a);
	for (int j = 0; j < sp.nk; j++)
		row.str[j].len = (1u << 30) - 1;
	SIFT_CHECK(!pgk_put_to(&sp, &out, 0, false, &row));
	pgshim_reset();
}

/* A text key whose buffer would pass 32 bits, and a heap of more bytes than a size holds, are refused, not wrapped */
static void
test_topk_sizes_never_wrap(void)
{
	static _Alignas(64) uint8 slab[4096];
	SiftArena	a;
	SiftParTopK tk;
	const SiftParGroupSpec sp = {.nk = 1,.strs = 1};
	const SiftParGroupRow r = {.str = {{(const uint8 *) "", UINT32_C(0x80000001)}}};
	const SiftTopEnt cand = {.candidate = &r};

	sift_arena_init(&a, slab, sizeof(slab));
	SIFT_CHECK(!sift_par_topk_init(&tk, &a, 4, SIZE_MAX / 2, 0, NULL, NULL, NULL) && a.used == 0);
	SIFT_CHECK(sift_par_topk_init(&tk, &a, 1, top_ent_bytes(&sp), 1024, ent_better, ent_store, &sp));
	SIFT_CHECK(!sift_par_topk_offer(&tk, &cand) && tk.n == 0);
}

int
main(void)
{
	pgshim_keep();
	test_full_width_radix();
	test_mixed_record_size_does_not_wrap();
	test_topk_sizes_never_wrap();
	test_deliver_whole_or_nothing();
	test_radix_fits_is_an_upper_bound();
	test_single_text_key_64bit_count();
	test_wide_sums_128bit_carry();
	test_null_keys_and_minmax_semantics();
	test_topk_int64_max_vs_null_nonfinal_key();
	par_host_before_shmem_exit();
	par_host_proc_exit();
	return sift_check_summary();
}
