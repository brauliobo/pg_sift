/*
 * agg/distinct_ht_two.c - regression tests for Batch 19B:
 *   C12:    uint32 doubling overflow guards in agg/ht/generic.c and agg/ht/ht.c
 *   T3-7:   SiftFusedDistinct tight-budget buckets_dedup failure propagation
 *   T4-16a: SiftDu64G::bucket_dedup budget check before growing d->scratch
 *   T3-8:   TwoHash disjoint spill partition bits + recursive repartitioning for skewed partitions
 */
#include "postgres.h"

#include <signal.h>

#include "agg/distinct/fused.h"
#include "agg/distinct/u64.h"
#include "agg/ht/generic.c"
#include "agg/ht/ht.h"
#include "agg/two/hash.c"
#include "core/hash.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

int			work_mem = 4096;
const TupleTableSlotOps TTSOpsMinimalTuple;
const TupleTableSlotOps TTSOpsVirtual;
ErrorContextCallback *error_context_stack = NULL;

void
sift_mem_release_os(Size freed_bytes)
{
	(void) freed_bytes;
}

int
set_errcontext_domain(const char *domain)
{
	(void) domain;
	return 0;
}

int
errcontext_msg(const char *fmt,...)
{
	(void) fmt;
	return 0;
}

Size
add_size(Size a, Size b)
{
	Size		n;

	SIFT_CHECK(!__builtin_add_overflow(a, b, &n));
	return n;
}

/* ---- minimal TupleTableSlot / Datum / Expr stubs for TwoHash spill tests ---- */

typedef struct TestTuple
{
	MinimalTupleData hdr;
	int64		key;
	int64		row_id;
	char		pad[48];
} TestTuple;

typedef struct TestSlot
{
	TupleTableSlot base;
	MinimalTuple mtup;
	bool		all_null;
} TestSlot;

static uint64 test_probe_hash_calls = 0;

TupleTableSlot *
MakeSingleTupleTableSlot(TupleDesc tupdesc, const TupleTableSlotOps *tts_ops)
{
	TestSlot   *s = palloc0(sizeof(TestSlot));

	(void) tupdesc;
	(void) tts_ops;
	return &s->base;
}

void
ExecDropSingleTupleTableSlot(TupleTableSlot *slot)
{
	pfree(slot);
}

TupleTableSlot *
ExecStoreAllNullTuple(TupleTableSlot *slot)
{
	TestSlot   *s = (TestSlot *) slot;

	s->mtup = NULL;
	s->all_null = true;
	return slot;
}

TupleTableSlot *
ExecStoreMinimalTuple(MinimalTuple mtup, TupleTableSlot *slot, bool shouldFree)
{
	TestSlot   *s = (TestSlot *) slot;

	(void) shouldFree;
	s->mtup = mtup;
	s->all_null = false;
	return slot;
}

MinimalTuple
ExecFetchSlotMinimalTuple(TupleTableSlot *slot, bool *shouldFree)
{
	TestSlot   *s = (TestSlot *) slot;

	*shouldFree = false;
	return s->mtup;
}

Size
datumEstimateSpace(Datum value, bool isnull, bool typByVal, int typLen)
{
	(void) value;
	(void) isnull;
	(void) typByVal;
	(void) typLen;
	return 1 + sizeof(int64);
}

void
datumSerialize(Datum value, bool isnull, bool typByVal, int typLen, char **start_address)
{
	int64		v = isnull ? 0 : DatumGetInt64(value);

	(void) typByVal;
	(void) typLen;
	(*start_address)[0] = isnull ? 1 : 0;
	memcpy(*start_address + 1, &v, sizeof(v));
	*start_address += 1 + sizeof(v);
}

Datum
datumRestore(char **start_address, bool *isnull)
{
	int64		v = 0;

	*isnull = (*start_address)[0] != 0;
	memcpy(&v, *start_address + 1, sizeof(v));
	*start_address += 1 + sizeof(v);
	return Int64GetDatum(v);
}

static Datum
test_eval_expr(ExprState *state, ExprContext *econtext, bool *isNull)
{
	const bool	is_cell = (state->resnull == true);
	TestSlot   *s = (TestSlot *) (is_cell ? econtext->ecxt_scantuple : econtext->ecxt_outertuple);
	const TestTuple *t = (const TestTuple *) s->mtup;

	if (is_cell)
		test_probe_hash_calls++;
	*isNull = false;
	return Int64GetDatum(t->key);
}

Datum
FunctionCall1Coll(FmgrInfo *flinfo, Oid collation, Datum arg1)
{
	const uint32 k = (uint32) DatumGetInt64(arg1);

	(void) flinfo;
	(void) collation;
	return UInt32GetDatum(murmurhash32(k));
}

Datum
FunctionCall2Coll(FmgrInfo *flinfo, Oid collation, Datum arg1, Datum arg2)
{
	(void) flinfo;
	(void) collation;
	return BoolGetDatum(DatumGetInt64(arg1) == DatumGetInt64(arg2));
}

/* ---- C12: uint32 doubling overflow guards in ht/generic.c and ht/ht.c ---- */

static void
call_genkey_grow_table(void *arg)
{
	grow_table((SiftGenKey *) arg);
}

static void
call_genkey_grow_values(void *arg)
{
	grow_values((SiftGenKey *) arg);
}

static void
test_c12_genkey_overflow_guards(void)
{
	SiftGenKey	k = {
		.cx = CurrentMemoryContext,
		.slots = (uint32) 1 << 31,
		.cap = (uint32) 1 << 31,
	};

	SIFT_CHECK(!pgshim_try(call_genkey_grow_table, &k));
	SIFT_CHECK(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED);
	SIFT_CHECK(k.slots == ((uint32) 1 << 31));
	pgshim_reset();

	SIFT_CHECK(!pgshim_try(call_genkey_grow_values, &k));
	SIFT_CHECK(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED);
	SIFT_CHECK(k.cap == ((uint32) 1 << 31));
	pgshim_reset();
}

static void
call_ht_ext_overflow(void *arg)
{
	SiftSaltedHT *ht = arg;
	const SiftInlineKey16 key = {.u64 = {1, 0}};
	bool		found = false;

	(void) sift_ht_upsert(ht, sift_fmix64(1), &key, &found);
}

static void
test_c12_ht_ext_overflow_guard(void)
{
	SiftSaltedHT ht;

	sift_ht_init_ex(&ht, 64, false, 16, SIFT_HT_NO_EXT);
	ht.ext_cap = (uint32) 1 << 31;
	ht.ext_used = ht.ext_cap;
	SIFT_CHECK(!pgshim_try(call_ht_ext_overflow, &ht));
	SIFT_CHECK(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED);
	SIFT_CHECK(ht.ext_cap == ((uint32) 1 << 31));
	ht.ext_cap = 0;
	ht.ext_used = 0;
	sift_ht_destroy(&ht);
	pgshim_reset();
}

/* ---- T3-7: SiftFusedDistinct tight-budget buckets_dedup propagation ---- */

static uint64
next_in_bucket0(uint64 *cursor)
{
	while (sift_du64_pair_hash(*cursor, 0) >> 58 != 0)
		(*cursor)++;
	return (*cursor)++;
}

static void
fused_count_cb(void *arg, uint32 gid, uint64 val, uint64 mask)
{
	uint64	   *n = arg;

	(void) gid;
	(void) val;
	SIFT_CHECK(mask == 1);
	(*n)++;
}

static void
test_t3_7_fused_buckets_dedup_propagates_budget_failure(void)
{
	SiftFusedDistinct *f = sift_fused_create_ex(CurrentMemoryContext, 16 * 1024 * 1024, 64);
	uint64		cur = 100000;
	uint32		gids[64];
	uint64		vals[64];
	uint64		masks[64];
	uint64		tight;
	uint32		done;
	uint64		visited = 0;

	/* 45 distinct entries force transition to bucket mode (radix_cap=64, 45*10 > 64*7) */
	for (uint64 v = 1; v <= 45; v++)
		SIFT_CHECK(sift_fused_add(f, 0, v, 1));
	/* 127 fresh entries into bucket 0: below dedup threshold 128 and below bucket cap 256 */
	for (uint32 i = 0; i < 127; i++)
		SIFT_CHECK(sift_fused_add(f, 0, next_in_bucket0(&cur), 1));

	/* Lock budget to current bytes so scratch growth during buckets_dedup cannot fit */
	tight = sift_fused_bytes(f);
	sift_fused_set_budget(f, tight);

	for (uint32 i = 0; i < 64; i++)
	{
		gids[i] = 0;
		vals[i] = next_in_bucket0(&cur);
		masks[i] = 1;
	}
	done = sift_fused_add_batch(f, gids, vals, masks, 64);
	/* Must stop when buckets_dedup hits the budget instead of looping per tuple */
	SIFT_CHECKF(done < 64, "expected tight-budget buckets_dedup to propagate failure, got done=%u", done);
	SIFT_CHECK(sift_fused_bytes(f) <= tight);

	pgshim_reset_peak_bytes();
	sift_fused_each(f, fused_count_cb, &visited);
	SIFT_CHECK(pgshim_peak_bytes() == 0);
	SIFT_CHECKF(visited == 45 + 127 + done, "expected %llu distinct entries, got %llu",
				(unsigned long long) (45 + 127 + done), (unsigned long long) visited);
	sift_fused_free(f);
	pgshim_reset();
}

/* ---- T4-16a: SiftDu64G::bucket_dedup respects d->budget before growing scratch ---- */

static void
du64g_sum_cb(void *arg, uint32 gid, uint64 count)
{
	uint64	   *total = arg;

	(void) gid;
	*total += count;
}

static void
test_t4_16a_du64g_bucket_dedup_budget(void)
{
	/* Path A: grow > 0 triggers bucket_dedup(d, b) when scratch_cap == 0 */
	{
		SiftDu64G  *d = sift_du64g_create_ex(CurrentMemoryContext, 16 * 1024 * 1024, 256);
		uint64		cur = 200000;
		uint64		first_b0;
		uint64		tight;
		uint64		total = 0;
		uint32		b0_added = 0;
		uint32		distinct_added = 0;

		/* 180 entries transition to bucket mode (180*10 > 256*7); dedup threshold is 512 */
		for (uint64 v = 1; v <= 180; v++)
			SIFT_CHECK(sift_du64g_add(d, 0, v));

		first_b0 = next_in_bucket0(&cur);
		/* Count how many of 1..180 landed in bucket 0 */
		for (uint64 v = 1; v <= 180; v++)
			if (sift_du64_pair_hash(v, 0) >> 58 == 0)
				b0_added++;
		/* Fill bucket 0 to exact cap 256 with distinct + duplicates, staying below fresh=512 */
		SIFT_CHECK(sift_du64g_add(d, 0, first_b0));
		distinct_added++;
		b0_added++;
		for (uint32 i = 0; i < 100 && b0_added < 256; i++)
		{
			SIFT_CHECK(sift_du64g_add(d, 0, next_in_bucket0(&cur)));
			distinct_added++;
			b0_added++;
		}
		while (b0_added < 256)
		{
			SIFT_CHECK(sift_du64g_add(d, 0, first_b0));
			b0_added++;
		}

		tight = sift_du64g_bytes(d);
		sift_du64g_set_budget(d, tight);
		/* Next insert into full bucket 0 needs scratch to dedup; must fail without blowing budget */
		SIFT_CHECK(!sift_du64g_add(d, 0, first_b0));
		SIFT_CHECKF(sift_du64g_bytes(d) <= tight, "du64g exceeded budget: %llu > %llu",
					(unsigned long long) sift_du64g_bytes(d), (unsigned long long) tight);

		/* Final drain must still deduplicate accurately */
		sift_du64g_groups(d, du64g_sum_cb, &total);
		SIFT_CHECKF(total == 180 + distinct_added, "expected %llu distinct, got %llu",
					(unsigned long long) (180 + distinct_added), (unsigned long long) total);
		sift_du64g_free(d);
		pgshim_reset();
	}

	/* Path B: fresh >= threshold triggers buckets_dedup(d) with tight budget */
	{
		SiftDu64G  *d = sift_du64g_create_ex(CurrentMemoryContext, 16 * 1024 * 1024, 64);
		uint64		cur = 300000;
		uint32		gids[64];
		uint64		vals[64];
		uint64		tight;
		uint32		done;
		uint64		total = 0;

		for (uint64 v = 1; v <= 45; v++)
			SIFT_CHECK(sift_du64g_add(d, 0, v));
		for (uint32 i = 0; i < 127; i++)
			SIFT_CHECK(sift_du64g_add(d, 0, next_in_bucket0(&cur)));

		tight = sift_du64g_bytes(d);
		sift_du64g_set_budget(d, tight);
		for (uint32 i = 0; i < 64; i++)
		{
			gids[i] = 0;
			vals[i] = next_in_bucket0(&cur);
		}
		done = sift_du64g_add_batch(d, gids, vals, 64);
		SIFT_CHECKF(done < 64, "expected du64g buckets_dedup to propagate failure, got done=%u", done);
		SIFT_CHECKF(sift_du64g_bytes(d) <= tight, "du64g exceeded budget: %llu > %llu",
					(unsigned long long) sift_du64g_bytes(d), (unsigned long long) tight);

		sift_du64g_groups(d, du64g_sum_cb, &total);
		SIFT_CHECK(total == 45 + 127 + done);
		sift_du64g_free(d);
		pgshim_reset();
	}
}

/* ---- T3-8: TwoHash disjoint spill partition bits & recursive repartitioning ---- */

static void
init_test_two_hash(TwoHash *h, uint32 nparts, uint64 budget, bool left, ExprContext *ec, ExprState *cell_es, ExprState *spine_es)
{
	memset(h, 0, sizeof(*h));
	memset(ec, 0, sizeof(*ec));
	memset(cell_es, 0, sizeof(*cell_es));
	memset(spine_es, 0, sizeof(*spine_es));
	cell_es->evalfunc = test_eval_expr;
	cell_es->resnull = true;	/* tag as cell expr */
	spine_es->evalfunc = test_eval_expr;
	spine_es->resnull = false;	/* tag as spine expr */

	h->nkeys = 1;
	h->cell_key = palloc(sizeof(ExprState *));
	h->spine_key = palloc(sizeof(ExprState *));
	h->cell_key[0] = cell_es;
	h->spine_key[0] = spine_es;
	h->eq = palloc0(sizeof(FmgrInfo));
	h->spine_eq = palloc0(sizeof(FmgrInfo));
	h->eq[0].fn_oid = 1;
	h->spine_eq[0].fn_oid = 1;
	h->cell_hash = palloc0(sizeof(FmgrInfo));
	h->spine_hash = palloc0(sizeof(FmgrInfo));
	h->coll = palloc0(sizeof(Oid));
	h->null_safe = palloc0(sizeof(bool));
	h->key_len = palloc(sizeof(int16));
	h->key_byval = palloc(sizeof(bool));
	h->key_len[0] = sizeof(int64);
	h->key_byval[0] = true;
	h->cell_len = palloc(sizeof(int16));
	h->cell_byval = palloc(sizeof(bool));
	h->cell_len[0] = sizeof(int64);
	h->cell_byval[0] = true;
	h->probe = palloc0(sizeof(Datum));
	h->probe_null = palloc0(sizeof(bool));
	h->keys = palloc0(sizeof(Datum));
	h->key_nulls = palloc0(sizeof(bool));
	h->left = left;
	h->budget = budget;
	h->cx = CurrentMemoryContext;
	h->rows_cx = CurrentMemoryContext;
	h->eval_cx = CurrentMemoryContext;
	h->probe_cx = CurrentMemoryContext;
	h->econtext = ec;
	h->slot = MakeSingleTupleTableSlot(NULL, &TTSOpsMinimalTuple);
	h->nparts = nparts;
	h->spill = sift_spill_create(h->cx, nparts);
}

static void
spill_test_spine_row(TwoHash *h, int64 key, int64 row_id)
{
	TestTuple	t;
	TestSlot	slot;
	HashRow		r;

	memset(&t, 0, sizeof(t));
	t.hdr.t_len = sizeof(t);
	t.key = key;
	t.row_id = row_id;
	memset(&slot, 0, sizeof(slot));
	slot.mtup = &t.hdr;
	h->econtext->ecxt_outertuple = &slot.base;
	r = (HashRow) {.tuple = &t.hdr, .key = h->keys, .isnull = h->key_nulls};
	r.hash = keys_hash(h, h->spine_key, h->spine_hash, r.key, r.isnull);
	spill_row(h, &r);
}

static void
test_t3_8_disjoint_spill_partition_bits(void)
{
	TwoHash		h;
	ExprContext ec;
	ExprState	cell_es,
				spine_es;
	uint32		best_p = 0;
	uint64		best_n = 0;
	bool		pending = false;
	uint64		pending_hash = 0;
	uint32		pending_len = 0;
	int64		nonempty = 0;
	int64		max_chain = 0;

	init_test_two_hash(&h, 64, 16 * 1024 * 1024, false, &ec, &cell_es, &spine_es);
	for (int64 i = 0; i < 4096; i++)
		spill_test_spine_row(&h, i, i);

	for (uint32 p = 0; p < h.nparts; p++)
	{
		const uint64 n = sift_spill_part_records(h.spill, p);

		if (n > best_n)
		{
			best_n = n;
			best_p = p;
		}
	}
	SIFT_CHECK(best_n >= 40);

	sift_spill_rewind(h.spill, best_p);
	SIFT_CHECK(load_spilled_chunk(&h, h.spill, best_p, &pending, &pending_hash, &pending_len));
	SIFT_CHECK(!pending && (uint64) h.nrows == best_n);

	for (uint64 b = 0; b <= h.mask; b++)
	{
		int64		len = 0;

		for (int64 cur = h.bucket[b]; cur >= 0; cur = h.row[cur].next)
			len++;
		if (len > 0)
		{
			nonempty++;
			if (len > max_chain)
				max_chain = len;
		}
	}
	/*
	 * With disjoint partition vs bucket bits, rows in one spill partition spread across
	 * the whole hash table (~40-55% non-empty buckets, short chains <= 10). With shared
	 * low bits, only nb / nparts = 2 buckets are non-empty and max_chain blows up (~35+).
	 */
	SIFT_CHECKF(nonempty >= h.nrows / 2,
				"spill partition bits collide with bucket mask: nonempty=%lld nrows=%lld nb=%llu max_chain=%lld",
				(long long) nonempty, (long long) h.nrows, (unsigned long long) (h.mask + 1), (long long) max_chain);
	SIFT_CHECKF(max_chain <= 10,
				"bucket chain blowup in spilled partition: max_chain=%lld nonempty=%lld nrows=%lld",
				(long long) max_chain, (long long) nonempty, (long long) h.nrows);

	sift_spill_free(h.spill);
	ExecDropSingleTupleTableSlot(h.slot);
	pgshim_reset();
}

typedef struct JoinCheckCtx
{
	uint64		matched_distinct;
	uint64		matched_skew;
	uint64		unmatched;
	uint64		bad_pairs;
} JoinCheckCtx;

static void
join_emit_cb(void *arg, TupleTableSlot *cell, TupleTableSlot *spine)
{
	JoinCheckCtx *ctx = arg;
	const TestSlot *cs = (const TestSlot *) cell;
	const TestSlot *ss = (const TestSlot *) spine;
	const TestTuple *st = (const TestTuple *) ss->mtup;

	if (cs == NULL || cs->all_null || cs->mtup == NULL)
	{
		/* Unmatched spine rows must be the odd distinct keys */
		if (st->key < 0 || st->key >= 3000 || (st->key & 1) == 0)
			ctx->bad_pairs++;
		else
			ctx->unmatched++;
		return;
	}
	const TestTuple *ct = (const TestTuple *) cs->mtup;

	if (ct->key != st->key)
	{
		ctx->bad_pairs++;
		return;
	}
	if (st->key == 999999)
		ctx->matched_skew++;
	else
		ctx->matched_distinct++;
}

static void
test_t3_8_recursive_repartition_and_skew(void)
{
	TwoHash		h;
	ExprContext ec;
	ExprState	cell_es,
				spine_es;
	JoinCheckCtx ctx = {0};
	TupleDescData dummy_desc = {0};

	/*
	 * Small 4 KiB budget (~24 rows per in-memory hash table) with only 16 initial
	 * partitions, 3000 distinct keys (~190 rows/part >> budget) plus 200 skewed rows
	 * on key 999999. Recursive repartitioning splits the 3000 distinct keys so each
	 * distinct-key cell is probed once instead of ~8x, while falling back cleanly to
	 * chunked join for the identical-hash heavy hitter.
	 */
	init_test_two_hash(&h, 16, 4096, true, &ec, &cell_es, &spine_es);
	for (int64 k = 0; k < 3000; k++)
		spill_test_spine_row(&h, k, k);
	for (int64 i = 0; i < 200; i++)
		spill_test_spine_row(&h, 999999, 10000 + i);

	/* Put cells for even distinct keys (1500 cells) + 2 cells for skewed key 999999 */
	for (int64 k = 0; k < 3000; k += 2)
	{
		TestTuple	ct;
		TestSlot	cslot;

		memset(&ct, 0, sizeof(ct));
		ct.hdr.t_len = sizeof(ct);
		ct.key = k;
		ct.row_id = k;
		memset(&cslot, 0, sizeof(cslot));
		cslot.mtup = &ct.hdr;
		sift_two_hash_put_cell(&h, &cslot.base);
	}
	for (int64 i = 0; i < 2; i++)
	{
		TestTuple	ct;
		TestSlot	cslot;

		memset(&ct, 0, sizeof(ct));
		ct.hdr.t_len = sizeof(ct);
		ct.key = 999999;
		ct.row_id = i;
		memset(&cslot, 0, sizeof(cslot));
		cslot.mtup = &ct.hdr;
		sift_two_hash_put_cell(&h, &cslot.base);
	}

	test_probe_hash_calls = 0;
	sift_two_hash_join_spilled(&h, &dummy_desc, join_emit_cb, &ctx);

	SIFT_CHECKF(ctx.bad_pairs == 0, "unexpected bad join pairs: %llu", (unsigned long long) ctx.bad_pairs);
	SIFT_CHECKF(ctx.matched_distinct == 1500, "expected 1500 distinct matches, got %llu",
				(unsigned long long) ctx.matched_distinct);
	SIFT_CHECKF(ctx.matched_skew == 400, "expected 400 skewed matches, got %llu",
				(unsigned long long) ctx.matched_skew);
	SIFT_CHECKF(ctx.unmatched == 1500, "expected 1500 unmatched LEFT JOIN rows, got %llu",
				(unsigned long long) ctx.unmatched);
	/*
	 * Without recursive repartitioning, 1500 cells are re-probed ~8 times each (~12,000+ probes).
	 * With recursive repartitioning, each distinct-key cell is probed once (~1500 + ~18 skew probes).
	 */
	SIFT_CHECKF(test_probe_hash_calls <= 2500,
				"recursive repartitioning did not avoid chunk rescans: cell_probes=%llu",
				(unsigned long long) test_probe_hash_calls);

	if (h.spill != NULL)
		sift_spill_free(h.spill);
	if (h.cell_spill != NULL)
		sift_spill_free(h.cell_spill);
	ExecDropSingleTupleTableSlot(h.slot);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	if (unit_wants("c12_genkey"))
		test_c12_genkey_overflow_guards();
	if (unit_wants("c12_ht_ext"))
		test_c12_ht_ext_overflow_guard();
	if (unit_wants("t3_7_fused"))
		test_t3_7_fused_buckets_dedup_propagates_budget_failure();
	if (unit_wants("t4_16a_du64g"))
		test_t4_16a_du64g_bucket_dedup_budget();
	if (unit_wants("t3_8_disjoint"))
		test_t3_8_disjoint_spill_partition_bits();
	if (unit_wants("t3_8_repart"))
		test_t3_8_recursive_repartition_and_skew();
	return sift_check_summary();
}
