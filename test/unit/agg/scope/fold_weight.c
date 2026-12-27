/*
 * agg/scope/fold_weight.c - unit+ASan test for sift_agg_scope_fold weighted fold (T3-12):
 * verifies O(1) weighted scaling of COUNT/SUM/AVG, single-pass MIN/MAX/DISTINCT,
 * numeric NaN, wide numeric, float8 fsum, and fallback parity.
 */
#include "postgres.h"

#include <math.h>
#include <string.h>

#include "catalog/pg_type_d.h"

#include "agg/planning.h"
#include "agg/cost/ffi.h"
#include "agg/group/ffi.h"
#include "agg/scope/ffi.h"
#include "core/hash.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static inline bool
sift_agg_kind_distinct(SiftAggKind kind)
{
	return kind == SAGG_COUNT_DISTINCT || kind == SAGG_SUM_DISTINCT || kind == SAGG_AVG_DISTINCT;
}

static inline int64
acc_count(const SiftAggCall *a, const AggAcc *acc)
{
	if (a->kind == SAGG_COUNT_DISTINCT)
		return (int64) acc->v0 + (acc->aux != 0);
	return acc->n + acc->aux;
}

static inline SiftI128
sift_i128_of_i64(int64 v)
{
	SiftI128	r = {(uint64) v, v < 0 ? -1 : 0};

	return r;
}


bool		sift_agg_exact_float = false;
int			work_mem = 4096;

void
sift_agg_wide_overflow(void)
{
	ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("wide overflow")));
}

void
float_overflow_error(void)
{
	ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("float overflow")));
}

Datum
sift_agg_vec_datum(const SiftVec *v, uint16 row, Oid typid, int scale, bool *isnull)
{
	(void) typid;
	(void) scale;
	if (!is_valid(v, row))
	{
		*isnull = true;
		return (Datum) 0;
	}
	*isnull = false;
	return Int64GetDatum(sift_vec_int(v, row));
}

bool
sift_agg_group_takes_cells(const SiftAggGroup *g)
{
	return !g->frozen;
}

#define MAX_MOCK_AGGS 16
#define MAX_DIST_VALS 64

static AggAcc mock_acc[MAX_MOCK_AGGS];
static int64 mock_dist_vals[MAX_DIST_VALS];
static int	mock_dist_n;
static uint64 update_calls;
static uint64 cells_calls;

static void
mock_reset(void)
{
	memset(mock_acc, 0, sizeof(mock_acc));
	mock_dist_n = 0;
	update_calls = 0;
	cells_calls = 0;
}

static void
mock_dist_add(int64 x)
{
	for (int i = 0; i < mock_dist_n; i++)
		if (mock_dist_vals[i] == x)
			return;
	SIFT_CHECK(mock_dist_n < MAX_DIST_VALS);
	mock_dist_vals[mock_dist_n++] = x;
}

static void
mock_fold_one(const SiftAggCall *a, AggAcc *acc, const SiftVec *v, uint16 r)
{
	if (a->kind == SAGG_COUNT_STAR)
	{
		acc->n++;
		return;
	}
	if (!is_valid(v, r))
	{
		if (sift_agg_agg_takes_nan(a) && acc_nan_row(v, r))
		{
			if (group_sum_wide(a))
				acc_wide_set_nan(acc);
			else if (a->kind == SAGG_COUNT_DISTINCT)
				acc->aux = 1;
			else
				acc->aux++;
		}
		return;
	}
	switch (a->kind)
	{
		case SAGG_COUNT:
			acc->n++;
			break;
		case SAGG_SUM:
		case SAGG_AVG:
			if (v->type == SVEC_F64)
				group_sum_f64(acc, ((const double *) v->data)[r], sift_agg_nan_op(a));
			else if (group_sum_wide(a))
			{
				if (v->type == SVEC_NUM128)
					acc_wide_add_i128(acc, ((const SiftI128 *) v->data)[r]);
				else
					acc_wide_add_i64(acc, sift_vec_int(v, r));
			}
			else
			{
				SiftI128	s = acc_i128(acc);

				sift_i128_add(&s, v->type == SVEC_NUM128 ? ((const SiftI128 *) v->data)[r] : sift_i128_of_i64(sift_vec_int(v, r)));
				acc_set_i128(acc, s);
			}
			acc->n++;
			break;
		case SAGG_MIN:
		case SAGG_MAX:
			{
				const int64 x = sift_vec_int(v, r);
				const bool	mn = a->kind == SAGG_MIN;

				if (acc->n == 0 || (mn ? x < (int64) acc->v0 : x > (int64) acc->v0))
					acc->v0 = (uint64) x;
				acc->n++;
			}
			break;
		case SAGG_COUNT_DISTINCT:
			mock_dist_add(sift_vec_int(v, r));
			acc->v0 = (uint64) mock_dist_n;
			break;
		case SAGG_STDDEV_POP:
			acc->n++;
			break;
		default:
			break;
	}
}

void
sift_agg_group_update(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)
{
	(void) keyvec;
	update_calls++;
	for (uint16 r = 0; r < bs->n_raw; r++)
	{
		if (!(bs->mask[r >> 6] & (UINT64CONST(1) << (r & 63))))
			continue;
		for (int j = 0; j < g->spec->naggs; j++)
			mock_fold_one(&g->spec->agg[j], &mock_acc[j], argvec[j], r);
	}
}

void
sift_agg_group_update_cells(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec, const AggAcc *acc)
{
	const int	naggs = g->spec->naggs;

	(void) keyvec;
	(void) argvec;
	cells_calls++;
	for (uint16 r = 0; r < bs->n_raw; r++)
	{
		if (!(bs->mask[r >> 6] & (UINT64CONST(1) << (r & 63))))
			continue;
		for (int j = 0; j < naggs; j++)
		{
			const SiftAggCall *a = &g->spec->agg[j];

			if (sift_agg_kind_distinct(a->kind))
				continue;
			sift_agg_acc_combine(group_acc_op(a), sift_agg_nan_op(a), &mock_acc[j], &acc[(Size) r * naggs + j]);
		}
	}
}

static void
put_weight(SiftScopeWeights *w, int64 member, uint32 count)
{
	Datum		val = Int64GetDatum(member);
	uint32		i = (uint32) sift_fmix64((uint64) val) & w->mask;

	while (w->entries[i].count != 0 && w->entries[i].member != val)
		i = (i + 1) & w->mask;
	w->entries[i].member = val;
	w->entries[i].count = count;
}

static void
test_weighted_fold_mixed_aggs(void)
{
	SiftScopeMemberWeight entries[16] = {0};
	SiftScopeWeights w = {
		.col = {.attno = 1,.typid = INT8OID},
		.entries = entries,
		.mask = 15,
		.byval = true,
	};
	int64		members_data[5] = {10, 20, 30, 40, 50};
	int32		i32_data[5] = {7, -3, 11, 0, 5};
	int64		i64_data[5] = {100, -50, 25, 0, 100};
	double		f64_data[5] = {1.25, -0.5, 2.5, 0.0, 3.0};
	SiftI128	n128_data[5] = {
		sift_i128_of_i64(1000),
		sift_i128_of_i64(-250),
		sift_i128_of_i64(0),
		sift_i128_of_i64(999),
		sift_i128_of_i64(400)
	};
	int64		n64_data[5] = {1000, -250, 0, 999, 400};
	uint64		i32_valid[SIFT_VEC_WORDS] = {0x17};	/* row 3 is NULL */
	uint64		num_valid[SIFT_VEC_WORDS] = {0x1B};	/* row 2 is NaN (invalid + nan bit) */
	uint64		num_nan[SIFT_VEC_WORDS] = {0x04};
	SiftVec		v_mem = {.type = SVEC_I64,.all_valid = true,.data = members_data};
	SiftVec		v_i32 = {.type = SVEC_I32,.all_valid = false,.data = i32_data,.valid = i32_valid};
	SiftVec		v_i64 = {.type = SVEC_I64,.all_valid = true,.data = i64_data};
	SiftVec		v_f64 = {.type = SVEC_F64,.all_valid = true,.data = f64_data};
	SiftVec		v_n64 = {.type = SVEC_NUM64,.all_valid = false,.data = n64_data,.valid = num_valid,.nan = num_nan};
	SiftVec		v_wide = {.type = SVEC_NUM128,.all_valid = true,.data = n128_data};
	SiftAggCall aggs[10] = {
		{.kind = SAGG_COUNT_STAR},
		{.kind = SAGG_COUNT,.arg = {.typid = INT4OID}},
		{.kind = SAGG_SUM,.arg = {.typid = INT8OID}},
		{.kind = SAGG_AVG,.arg = {.typid = FLOAT8OID}},
		{.kind = SAGG_SUM,.arg = {.typid = NUMERICOID}},
		{.kind = SAGG_COUNT,.arg = {.typid = NUMERICOID}},
		{.kind = SAGG_SUM,.arg = {.typid = NUMERICOID,.derive = 1}},
		{.kind = SAGG_MIN,.arg = {.typid = INT8OID}},
		{.kind = SAGG_MAX,.arg = {.typid = INT8OID}},
		{.kind = SAGG_COUNT_DISTINCT,.arg = {.typid = INT8OID}},
	};
	SiftVec	   *args[10] = {NULL, &v_i32, &v_i64, &v_f64, &v_n64, &v_n64, &v_wide, &v_i64, &v_i64, &v_i64};
	SiftAggSpec spec = {.naggs = 10,.agg = aggs};
	SiftAggGroup group = {.spec = &spec};
	SiftBatchSel bs = {.n_raw = 5,.n_active = 5,.all_active = true};
	const uint32 mult[5] = {0, 1, 500, 10000, 7};
	AggAcc		expected[10];

	bs.mask[0] = 0x1F;
	for (int i = 0; i < 5; i++)
		if (mult[i] > 0)
			put_weight(&w, members_data[i], mult[i]);

	/* Compute naive unit-step reference */
	mock_reset();
	for (int r = 0; r < 5; r++)
		for (uint32 k = 0; k < mult[r]; k++)
			for (int j = 0; j < 10; j++)
				mock_fold_one(&aggs[j], &mock_acc[j], args[j], (uint16) r);
	memcpy(expected, mock_acc, sizeof(expected));

	/* Run sift_agg_scope_fold */
	mock_reset();
	group.filter_cached = true;
	sift_agg_scope_fold(&w, &v_mem, &group, &bs, NULL, args);
	SIFT_CHECK(!group.filter_cached);

	/* O(1) calls: exactly 1 base update + 1 weighted cells merge */
	SIFT_CHECKF(update_calls == 1, "expected 1 update call, got %llu", (unsigned long long) update_calls);
	SIFT_CHECKF(cells_calls == 1, "expected 1 cells call, got %llu", (unsigned long long) cells_calls);

	/* Exact parity on every accumulator */
	SIFT_CHECKF(mock_acc[0].n == expected[0].n, "count(*): got %lld want %lld", (long long) mock_acc[0].n, (long long) expected[0].n);
	SIFT_CHECKF(mock_acc[1].n == expected[1].n, "count(i32): got %lld want %lld", (long long) mock_acc[1].n, (long long) expected[1].n);
	SIFT_CHECKF(mock_acc[2].n == expected[2].n && mock_acc[2].v0 == expected[2].v0 && mock_acc[2].v1 == expected[2].v1,
				"sum(i64) mismatch");
	SIFT_CHECKF(fsum_count(&mock_acc[3]) == fsum_count(&expected[3]) &&
				fabs(fsum_value(&mock_acc[3]) - fsum_value(&expected[3])) == 0.0,
				"avg(f64): got %.17g (n=%lld) want %.17g (n=%lld)",
				fsum_value(&mock_acc[3]), (long long) fsum_count(&mock_acc[3]),
				fsum_value(&expected[3]), (long long) fsum_count(&expected[3]));
	SIFT_CHECKF(mock_acc[4].n == expected[4].n && mock_acc[4].aux == expected[4].aux &&
				mock_acc[4].v0 == expected[4].v0 && mock_acc[4].v1 == expected[4].v1,
				"sum(num128+nan) mismatch");
	SIFT_CHECKF(acc_count(&aggs[5], &mock_acc[5]) == acc_count(&aggs[5], &expected[5]),
				"count(num128+nan): got %lld want %lld",
				(long long) acc_count(&aggs[5], &mock_acc[5]),
				(long long) acc_count(&aggs[5], &expected[5]));
	SIFT_CHECKF(mock_acc[6].n == expected[6].n && mock_acc[6].v0 == expected[6].v0 &&
				mock_acc[6].v1 == expected[6].v1 && mock_acc[6].aux == expected[6].aux,
				"sum(wide_num) mismatch");
	SIFT_CHECKF((int64) mock_acc[7].v0 == (int64) expected[7].v0, "min(i64) mismatch");
	SIFT_CHECKF((int64) mock_acc[8].v0 == (int64) expected[8].v0, "max(i64) mismatch");
	SIFT_CHECKF(mock_acc[9].v0 == expected[9].v0, "count(distinct i64): got %llu want %llu",
				(unsigned long long) mock_acc[9].v0, (unsigned long long) expected[9].v0);
	pgshim_reset();
}

static void
test_idempotent_only_single_pass(void)
{
	SiftScopeMemberWeight entries[8] = {0};
	SiftScopeWeights w = {.col = {.attno = 1,.typid = INT8OID},.entries = entries,.mask = 7,.byval = true};
	int64		mem_data[2] = {1, 2};
	int64		val_data[2] = {42, -9};
	SiftVec		v_mem = {.type = SVEC_I64,.all_valid = true,.data = mem_data};
	SiftVec		v_val = {.type = SVEC_I64,.all_valid = true,.data = val_data};
	SiftAggCall aggs[3] = {
		{.kind = SAGG_MIN,.arg = {.typid = INT8OID}},
		{.kind = SAGG_MAX,.arg = {.typid = INT8OID}},
		{.kind = SAGG_COUNT_DISTINCT,.arg = {.typid = INT8OID}},
	};
	SiftVec	   *args[3] = {&v_val, &v_val, &v_val};
	SiftAggSpec spec = {.naggs = 3,.agg = aggs};
	SiftAggGroup group = {.spec = &spec};
	SiftBatchSel bs = {.n_raw = 2,.n_active = 2,.all_active = true};

	bs.mask[0] = 0x3;
	put_weight(&w, 1, 50000);
	put_weight(&w, 2, 100000);
	mock_reset();
	sift_agg_scope_fold(&w, &v_mem, &group, &bs, NULL, args);
	SIFT_CHECKF(update_calls == 1 && cells_calls == 0,
				"idempotent-only expected update=1 cells=0, got update=%llu cells=%llu",
				(unsigned long long) update_calls, (unsigned long long) cells_calls);
	SIFT_CHECK((int64) mock_acc[0].v0 == -9 && (int64) mock_acc[1].v0 == 42 && mock_acc[2].v0 == 2);
	pgshim_reset();
}

static void
test_fallback_frozen_and_stddev(void)
{
	SiftScopeMemberWeight entries[8] = {0};
	SiftScopeWeights w = {.col = {.attno = 1,.typid = INT8OID},.entries = entries,.mask = 7,.byval = true};
	int64		mem_data[1] = {7};
	double		val_data[1] = {2.5};
	SiftVec		v_mem = {.type = SVEC_I64,.all_valid = true,.data = mem_data};
	SiftVec		v_val = {.type = SVEC_F64,.all_valid = true,.data = val_data};
	SiftAggCall aggs[2] = {
		{.kind = SAGG_COUNT_STAR},
		{.kind = SAGG_STDDEV_POP,.arg = {.typid = FLOAT8OID}},
	};
	SiftVec	   *args[2] = {NULL, &v_val};
	SiftAggSpec spec = {.naggs = 2,.agg = aggs};
	SiftAggGroup group = {.spec = &spec,.frozen = false};
	SiftBatchSel bs = {.n_raw = 1,.n_active = 1,.all_active = true};

	bs.mask[0] = 0x1;
	put_weight(&w, 7, 5);
	mock_reset();
	group.filter_cached = true;
	sift_agg_scope_fold(&w, &v_mem, &group, &bs, NULL, args);
	SIFT_CHECK(!group.filter_cached);
	SIFT_CHECKF(mock_acc[0].n == 5 && mock_acc[1].n == 5, "stddev fallback: n=%lld,%lld",
				(long long) mock_acc[0].n, (long long) mock_acc[1].n);

	/* Frozen table fallback with COUNT_STAR */
	spec.naggs = 1;
	group.frozen = true;
	mock_reset();
	sift_agg_scope_fold(&w, &v_mem, &group, &bs, NULL, args);
	SIFT_CHECKF(mock_acc[0].n == 5 && cells_calls == 0, "frozen fallback: n=%lld cells=%llu",
				(long long) mock_acc[0].n, (unsigned long long) cells_calls);
	pgshim_reset();
}

static SiftAggGroup *emit_group;
static uint64 emit_calls;

static void
emit_to_group(void *arg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)
{
	SIFT_CHECK(arg == &emit_calls);
	emit_calls++;
	sift_agg_group_update(emit_group, bs, keyvec, argvec);
}

/* The emit of a parallel participant: each row of a member as many times as its weight, the rows of no member never; equal to the fold */
static void
test_emit_repeats_weighted_rows(void)
{
	SiftScopeMemberWeight entries[16] = {0};
	SiftScopeWeights w = {.col = {.attno = 1,.typid = INT8OID},.entries = entries,.mask = 15,.byval = true};
	int64		mem_data[4] = {1, 2, 3, 99};
	int64		val_data[4] = {10, -4, 7, 1000};
	SiftVec		v_mem = {.type = SVEC_I64,.all_valid = true,.data = mem_data};
	SiftVec		v_val = {.type = SVEC_I64,.all_valid = true,.data = val_data};
	SiftAggCall aggs[5] = {
		{.kind = SAGG_COUNT_STAR},
		{.kind = SAGG_SUM,.arg = {.typid = INT8OID}},
		{.kind = SAGG_AVG,.arg = {.typid = INT8OID}},
		{.kind = SAGG_MIN,.arg = {.typid = INT8OID}},
		{.kind = SAGG_MAX,.arg = {.typid = INT8OID}},
	};
	SiftVec	   *args[5] = {NULL, &v_val, &v_val, &v_val, &v_val};
	SiftAggSpec spec = {.naggs = 5,.agg = aggs};
	SiftAggGroup group = {.spec = &spec};
	SiftBatchSel bs = {.n_raw = 4,.n_active = 4,.all_active = true};
	AggAcc		folded[5];

	bs.mask[0] = 0xF;
	put_weight(&w, 1, 1);
	put_weight(&w, 2, 3);
	put_weight(&w, 3, 2);
	mock_reset();
	sift_agg_scope_fold(&w, &v_mem, &group, &bs, NULL, args);
	memcpy(folded, mock_acc, sizeof(folded));
	mock_reset();
	emit_group = &group;
	emit_calls = 0;
	sift_agg_scope_emit(&w, &v_mem, &bs, NULL, args, emit_to_group, &emit_calls);
	SIFT_CHECKF(emit_calls == 3, "emit: one batch per weight step, got %llu", (unsigned long long) emit_calls);
	SIFT_CHECKF(mock_acc[0].n == 6, "emit count(*): got %lld want 6", (long long) mock_acc[0].n);
	for (int j = 0; j < 3; j++)
		SIFT_CHECKF(mock_acc[j].n == folded[j].n && mock_acc[j].v0 == folded[j].v0 && mock_acc[j].v1 == folded[j].v1,
					"emit agg %d differs from the fold", j);
	SIFT_CHECK((int64) mock_acc[3].v0 == -4 && (int64) mock_acc[4].v0 == 10 && mock_acc[3].v0 == folded[3].v0 && mock_acc[4].v0 == folded[4].v0);
	bs.mask[0] = 0x8;
	bs.n_active = 1;
	bs.all_active = false;
	emit_calls = 0;
	sift_agg_scope_emit(&w, &v_mem, &bs, NULL, args, emit_to_group, &emit_calls);
	SIFT_CHECKF(emit_calls == 0, "emit of no member: got %llu batches", (unsigned long long) emit_calls);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	test_weighted_fold_mixed_aggs();
	test_idempotent_only_single_pass();
	test_fallback_frozen_and_stddev();
	test_emit_repeats_weighted_rows();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_agg_exec_begin(SiftAggSpec *spec, struct PlanState *ps) { pgshim_unreached("sift_agg_exec_begin"); }
void sift_agg_exec_reset(const SiftAggSpec *spec) { pgshim_unreached("sift_agg_exec_reset"); }
void sift_agg_group_finish(SiftAggGroup *g) { pgshim_unreached("sift_agg_group_finish"); }
void sift_agg_group_free(SiftAggGroup *g) { pgshim_unreached("sift_agg_group_free"); }
SiftAggGroup * sift_agg_group_new(const SiftAggSpec *spec, MemoryContext cx, TupleDesc desc) { pgshim_unreached("sift_agg_group_new"); }
bool sift_agg_group_next(SiftAggGroup *g, Datum *values, bool *isnull) { pgshim_unreached("sift_agg_group_next"); }
int sift_agg_par_run(const struct SiftAggScanSrc *src, SiftAggGroup *group, struct ArrayType *members, AttrNumber member_col, Snapshot snap, SiftAggScanStats *stats, const char **why) { pgshim_unreached("sift_agg_par_run"); }
void sift_agg_qual_scankeys(PlanState *ps, List *jsonqual, Relation index, List *quals, int extra, ScanKey *keys, int *nkeys, IndexRuntimeKeyInfo **rtkeys, int *nrt) { pgshim_unreached("sift_agg_qual_scankeys"); }
int sift_agg_rel_card_leaf(Oid indexoid, int col) { pgshim_unreached("sift_agg_rel_card_leaf"); }
const SiftCardStatsView * sift_agg_rel_card_view(Oid reloid, bool is_table) { pgshim_unreached("sift_agg_rel_card_view"); }
void sift_agg_rescan_propagate(CustomScanState *node) { pgshim_unreached("sift_agg_rescan_propagate"); }
void sift_agg_scope_member_key(ScanKey key, AttrNumber col, struct ArrayType *members) { pgshim_unreached("sift_agg_scope_member_key"); }
Bitmapset * sift_agg_scope_parts_kept(const CustomScan *cs, PlanState *ps, int eflags) { pgshim_unreached("sift_agg_scope_parts_kept"); }
void sift_agg_scope_show(const ScopeShow *s, PlanState *ps, List *ancestors, struct ExplainState *es) { pgshim_unreached("sift_agg_scope_show"); }
void sift_agg_scope_show_scan(const SiftAggScanStats *stats, int workers, const char *serial_because, bool unnest, struct ExplainState *es) { pgshim_unreached("sift_agg_scope_show_scan"); }
ScopeSpec * sift_agg_scope_spec_unpack(const List *ints) { pgshim_unreached("sift_agg_scope_spec_unpack"); }
void sift_agg_source_close(Relation rel, bool is_table, LOCKMODE lockmode) { pgshim_unreached("sift_agg_source_close"); }
void sift_agg_source_enter(Relation source, bool is_table, Snapshot snap) { pgshim_unreached("sift_agg_source_enter"); }
Relation sift_agg_source_open(Oid reloid, bool is_table, LOCKMODE lockmode, SiftAggInput *in_out) { pgshim_unreached("sift_agg_source_open"); }
SiftAggSpec * sift_agg_spec_unpack(const List *l, ParamListInfo params) { pgshim_unreached("sift_agg_spec_unpack"); }
bool sift_agg_type_native(Oid typid) { pgshim_unreached("sift_agg_type_native"); }
MemoryContext sift_mem_allocset_create(MemoryContext parent, const char *name) { pgshim_unreached("sift_mem_allocset_create"); }
const SiftStoreOps * sift_store_ops_require(Oid relid, bool is_table) { pgshim_unreached("sift_store_ops_require"); }
