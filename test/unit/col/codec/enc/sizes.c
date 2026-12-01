#include "postgres.h"

#include "int.h"

extern void kt_cpu_init(void);

#define DENSE_COUNT (SIFT_SB_PAGES * MaxHeapTuplesPerPage)

typedef enum SizeShape
{
	SZ_DICT20, SZ_DICT3_NULLS, SZ_DATE_MONTH, SZ_DATE_YEAR, SZ_SMALL_INT, SZ_QTY, SZ_BOOL, SZ_TIMESTAMP, SZ_SEQ_ID, SZ_INT8, SZ_PRICE8,
	SZ_PRICE4, SZ_CONST, SZ_STORE_NULLS, SZ_ITEMS, SZ_NSHAPES
} SizeShape;

static const char *const size_status[] = {"new", "pending", "paid", "packed", "shipped", "delivered", "returned", "cancelled", "refunded",
	"on_hold", "backordered", "partial", "processing", "queued", "inspection", "fraud_check", "awaiting_pickup", "in_transit", "disputed", "closed"};

static void
size_value(TCtx *t, SizeShape shape, uint32 seq, SiftColValue *v)
{
	static const char *const channel[] = {"web", "store", "phone"};

	memset(v, 0, sizeof(*v));
	switch (shape)
	{
		case SZ_DICT20:
			v->v.s = size_status[RAND(t, 20)];
			break;
		case SZ_DICT3_NULLS:
			v->v.s = channel[RAND(t, 3)];
			break;
		case SZ_DATE_MONTH:
			v->v.i = 19000 + seq / 2400;
			break;
		case SZ_DATE_YEAR:
			v->v.i = 19000 + RAND(t, 365);
			break;
		case SZ_SMALL_INT:
			v->v.i = RAND(t, 101);
			break;
		case SZ_QTY:
			v->v.i = 1 + RAND(t, 5);
			break;
		case SZ_BOOL:
			v->v.i = RAND(t, 2);
			break;
		case SZ_TIMESTAMP:
			v->v.i = INT64CONST(1700000000000000) + (int64) RAND(t, 86400) * 1000000 + RAND(t, 1000000);
			break;
		case SZ_SEQ_ID:
			v->v.i = 1000000 + seq;
			break;
		case SZ_INT8:
			v->v.i = (int64) (pg_prng_uint64(&t->rng) >> 1);
			break;
		case SZ_PRICE8:
			v->v.f = RAND(t, 100000) / 100.0;
			break;
		case SZ_PRICE4:
			v->v.f = (double) (float4) (RAND(t, 100000) / 100.0);
			break;
		case SZ_CONST:
			v->v.i = 42;
			break;
		default:
			v->v.i = RAND(t, 51);
	}
	if (shape == SZ_DICT3_NULLS || shape == SZ_STORE_NULLS)
		v->isnull = RAND(t, 10) == 0;
	if (shape <= SZ_DICT3_NULLS)
		v->len = strlen(v->v.s);
}

static SiftColBatch *
size_batch(TCtx *t, SizeShape shape, SiftColSchema **schema)
{
	SiftColDef	defs[4];
	int			n = 1;
	SiftColStore store = shape <= SZ_DICT3_NULLS ? SIFT_COLS_STR : shape == SZ_PRICE8 ? SIFT_COLS_F8 : shape == SZ_PRICE4 ? SIFT_COLS_F4 : SIFT_COLS_INT;
	SiftColBatch *b;
	SiftColValue val[4],
				elem[3][8];
	SiftColValue *elems[4];
	SiftColRow	row = {.ncols = 1, .val = val, .elem = elems};
	char		skus[200][12];

	defs[0] = (SiftColDef) {0, -1, SIFT_COLK_SCALAR, store, 0, 1, store_type(store), "col"};
	if (shape == SZ_ITEMS)
	{
		defs[0] = (SiftColDef) {0, -1, SIFT_COLK_GROUP, SIFT_COLS_INT, 0, 1, SIFT_COLT_INT4, "items[]"};
		defs[1] = (SiftColDef) {1, 0, SIFT_COLK_SCALAR, SIFT_COLS_STR, 0, 1, SIFT_COLT_TEXT, "items[].sku"};
		defs[2] = (SiftColDef) {2, 0, SIFT_COLK_SCALAR, SIFT_COLS_INT, 0, 1, SIFT_COLT_INT4, "items[].qty"};
		defs[3] = (SiftColDef) {3, 0, SIFT_COLK_SCALAR, SIFT_COLS_F8, 0, 1, SIFT_COLT_FLOAT8, "items[].price"};
		n = 4;
		for (int i = 0; i < 200; i++)
			snprintf(skus[i], sizeof(skus[i]), "SKU-%05d", i * 37);
	}
	*schema = sift_cschema_create(CurrentMemoryContext, defs, n);
	b = sift_cbatch_create(CurrentMemoryContext, *schema);
	sift_cbatch_reset(b, 7);
	row.ncols = n;
	memset(elems, 0, sizeof(elems));
	for (uint32 i = 0; i < DENSE_COUNT; i++)
	{
		sift_key_to_tid(((uint64) (7 * SIFT_SB_PAGES + i / MaxHeapTuplesPerPage) << 16) | (1 + i % MaxHeapTuplesPerPage), &row.tid);
		if (shape == SZ_ITEMS)
		{
			memset(val, 0, sizeof(val));
			val[0].v.i = RAND(t, 6);
			for (int k = 0; k < val[0].v.i; k++)
			{
				const char *s = skus[RAND(t, 200)];

				memset(&elem[0][k], 0, sizeof(SiftColValue));
				memset(&elem[1][k], 0, sizeof(SiftColValue));
				memset(&elem[2][k], 0, sizeof(SiftColValue));
				elem[0][k].v.s = s;
				elem[0][k].len = strlen(s);
				elem[1][k].v.i = 1 + RAND(t, 5);
				elem[2][k].v.f = RAND(t, 100000) / 100.0;
			}
			elems[1] = elem[0];
			elems[2] = elem[1];
			elems[3] = elem[2];
		}
		else
			size_value(t, shape, i, &val[0]);
		sift_cbatch_add(b, &row);
	}
	return b;
}

int
main(void)
{
	static const double limits[SZ_NSHAPES] = {
		[SZ_DICT20] = 0.7, [SZ_DATE_MONTH] = 0.7, [SZ_QTY] = 0.45, [SZ_BOOL] = 0.2,
		[SZ_CONST] = 0.03, [SZ_SEQ_ID] = 2.2, [SZ_PRICE8] = 8.1,
	};
	TCtx		t = {0};

	kt_cpu_init();
	pg_prng_seed(&t.rng, 42);
	for (SizeShape shape = 0; shape < SZ_NSHAPES; shape++)
	{
		SiftColSchema *schema;
		SiftColBatch *b = size_batch(&t, shape, &schema);
		StringInfoData buf;
		Size		start;

		initStringInfo(&buf);
		sift_cunit_encode(b, NULL, NULL, NULL, true, false, NULL, &buf, &start, NULL);
		if (limits[shape] > 0)
			SIFT_CHECKF((double) (buf.len - start) / b->nrows < limits[shape], "shape %d", shape);
		pgshim_reset();
	}
	return sift_check_summary();
}
