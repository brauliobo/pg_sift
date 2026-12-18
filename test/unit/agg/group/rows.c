/*
 * test_group_rows - the records of the row spill of a grouped scan (agg/group/rows.c): fixed-width vector types
 * (including SVEC_NUM256) round-trip at their stride, and uint16 grouping-set IDs (0, 255, 256) survive
 * production header write and spill-file replay without 8-bit truncation.
 */
#include "postgres.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "agg/group/rows.c"

typedef struct ReplayedRow
{
	int			set_idx;
	int32		key;
	int64		arg;
} ReplayedRow;

static ReplayedRow replayed[16];
static int	n_replayed;

void
sift_agg_fifo_close(SiftAggFifo *f)
{
	(void) f;
}

void
group_update_set(SiftAggGroup *g, int set_idx, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)
{
	(void) g;
	for (uint16 r = 0; r < bs->n_raw; r++)
	{
		if (!((bs->mask[r >> 6] >> (r & 63)) & 1))
			continue;
		SIFT_CHECK(n_replayed < lengthof(replayed));
		replayed[n_replayed++] = (ReplayedRow) {
			.set_idx = set_idx,
			.key = ((const int32 *) keyvec[0]->data)[r],
			.arg = ((const int64 *) argvec[0]->data)[r],
		};
	}
}

static void
round_trip_set_ids(void)
{
	const int	want_sets[] = {0, 255, 256};
	SiftAggCall *agg = palloc0(sizeof(*agg));
	SiftAggSpec *spec = palloc0(sizeof(*spec));
	AggSet	   *sets = palloc0(257 * sizeof(*sets));
	SiftAggGroup *g = palloc0(sizeof(*g));
	int32	   *kdata = (int32 *) TYPEALIGN(SIFT_VEC_ALIGN, palloc0(VEC_BYTES));
	int64	   *adata = (int64 *) TYPEALIGN(SIFT_VEC_ALIGN, palloc0(VEC_BYTES));
	SiftVec		kv = {.data = kdata,.type = SVEC_I32,.dense = true,.all_valid = true,.len = lengthof(want_sets)};
	SiftVec		av = {.data = adata,.type = SVEC_I64,.dense = true,.all_valid = true,.len = lengthof(want_sets)};
	SiftVec    *keyvec[1] = {&kv};
	SiftVec    *argvec[2] = {&av, NULL};
	AggRows    *rs;

	spec->nkeys = 1;
	spec->naggs = 1;
	spec->agg = agg;
	g->cx = CurrentMemoryContext;
	g->spec = spec;
	g->nsets = 257;
	g->set = sets;
	g->budget = 64 * 1024;
	g->spilled = true;
	rs = rows_of(g);

	n_replayed = 0;
	for (uint16 i = 0; i < lengthof(want_sets); i++)
	{
		const int	s = want_sets[i];

		kdata[i] = 1000 + s;
		adata[i] = 10000 + s;
		/* Same hash keeps all three rows in one partition file so replay crosses set 255 -> 256 in order. */
		put_row(g, rs, &sets[s], keyvec, argvec, UINT64CONST(0x123456789abcdef0), i);
	}
	SIFT_CHECK(rs->puts == lengthof(want_sets));
	group_rows_drain(g);
	SIFT_CHECK(n_replayed == lengthof(want_sets));
	for (int i = 0; i < lengthof(want_sets); i++)
	{
		const int	s = want_sets[i];

		SIFT_CHECKF(replayed[i].set_idx == s, "row %d: replayed set_idx=%d, want %d", i, replayed[i].set_idx, s);
		SIFT_CHECKF(replayed[i].key == 1000 + s, "row %d: replayed key=%d, want %d", i, replayed[i].key, 1000 + s);
		SIFT_CHECKF(replayed[i].arg == 10000 + s, "row %d: replayed arg=%lld, want %d", i, (long long) replayed[i].arg, 10000 + s);
	}
	group_rows_free(g);
	SIFT_CHECK(pgshim_buffile_live() == 0);
}

static void
round_trip(SiftVecType type, uint16 r)
{
	const size_t width = sift_vec_cell_size(type);
	uint8	   *data = (uint8 *) TYPEALIGN(SIFT_VEC_ALIGN, palloc0(VEC_BYTES));
	const SiftVec v = {.data = data,.type = type,.dense = true,.all_valid = true,.len = SIFT_VEC_LEN};
	RowSlot		sl = {.data = (uint8 *) TYPEALIGN(SIFT_VEC_ALIGN, palloc0(VEC_BYTES))};
	SiftHugeBytes rec;
	RowInput	in;

	for (size_t i = 0; i < width; i++)
		data[(size_t) r * width + i] = (uint8) (r * 31 + i + 1);
	sift_hbytes_init(&rec, CurrentMemoryContext);
	sift_hbytes_init(&sl.bytes, CurrentMemoryContext);
	put_slot(&rec, &v, r);
	row_input(sift_hbytes_data(&rec), &in);
	SIFT_CHECK(in.len == width);
	slot_begin(&sl, &in.head);
	slot_add(&sl, r, &in);
	SIFT_CHECK(memcmp(sl.data + (size_t) r * width, data + (size_t) r * width, width) == 0);
}

int
main(void)
{
	const SiftVecType types[] = {SVEC_BOOL, SVEC_I32, SVEC_I64, SVEC_F64, SVEC_NUM64, SVEC_NUM128, SVEC_NUM256};

	for (int t = 0; t < lengthof(types); t++)
	{
		round_trip(types[t], 0);
		round_trip(types[t], 1);
		round_trip(types[t], SIFT_VEC_LEN - 1);
	}
	round_trip_set_ids();
	return sift_check_summary();
}
