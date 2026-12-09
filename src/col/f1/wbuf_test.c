/*
 * col/f1/wbuf_test.c - test-only SQL functions sift._test_col_wbuf_* for the write buffer lanes of the column engine (col/f1/wbuf/wbuf.c),
 * compiled only with SIFT_TESTING and registered by pg_sift_test. They run on an index of the BM25 access method created on an empty
 * table, which has the metapage, directory and free list the store layer needs and no segments; sift._test_col_wbuf_prepare gives it
 * the schema hash of the test schema, then rows are appended, sealed, read back, deleted from and verified without the index AM.
 *
 * The test schema is an order with its line items (leaf, parent group):
 *   0 order_id INT   1 tenant_id INT   2 status STR   3 total F8   4 weight F4   5 items GROUP
 *   6 items.category STR   7 items.sku STR   8 items.qty INT   9 items.price F8
 * Row `id` is a function of (seed, id): random values, NULLs, overflow flags, strings up to 255 bytes, every 1000th row with thousands of
 * items (a record of many pages). Its TID is a bijection of id, so rows reach the lanes out of key order and spread over many superblocks.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "access/relation.h"
#include "catalog/pg_type.h"
#include "common/pg_prng.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/builtins.h"
#include "utils/float.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/am.h"
#include "col/f1/maint/int.h"
#include "col/f1/wbuf.h"
#include "col/f1/wbuf/int.h"
#include "col/f1/test/int.h"
#include "core/f1/lane.h"
#include "core/inspect.h"
#include "core/meta_peek.h"
#include "core/f1/store/store.h"

PG_FUNCTION_INFO_V1(sift_test_col_wbuf_prepare);
PG_FUNCTION_INFO_V1(sift_test_col_wbuf_append);
PG_FUNCTION_INFO_V1(sift_test_col_wbuf_torn);
PG_FUNCTION_INFO_V1(sift_test_col_wbuf_long);
PG_FUNCTION_INFO_V1(sift_test_col_wbuf_rows);
PG_FUNCTION_INFO_V1(sift_test_col_wbuf_batches);
PG_FUNCTION_INFO_V1(sift_test_col_wbuf_keyed);
PG_FUNCTION_INFO_V1(sift_test_col_wbuf_pages);
PG_FUNCTION_INFO_V1(sift_test_col_dir_version);
PG_FUNCTION_INFO_V1(sift_test_col_gkept_stats);
PG_FUNCTION_INFO_V1(sift_test_col_mem_encodes);
PG_FUNCTION_INFO_V1(sift_test_col_set_stats);
extern PGDLLIMPORT uint64 sift_cseg_dict_blocks;	/* declared in col/f1/seg/int.h, which cannot be included next to maint_int.h */
uint64		sift_cseg_dict_blocks;

PG_FUNCTION_INFO_V1(sift_test_col_gdead_stats);
PG_FUNCTION_INFO_V1(sift_test_col_wbuf_delete);
PG_FUNCTION_INFO_V1(sift_test_col_wbuf_seal);
PG_FUNCTION_INFO_V1(sift_test_col_hold_maint);
PG_FUNCTION_INFO_V1(sift_test_col_wbuf_segments);
PG_FUNCTION_INFO_V1(sift_test_col_wbuf_reads);
PG_FUNCTION_INFO_V1(sift_test_arena_slots);
PG_FUNCTION_INFO_V1(sift_test_arena_gc);
PG_FUNCTION_INFO_V1(sift_test_wbuf_format);

#define NCOLS		10
#define ID_BITS		24
#define ID_MASK		((UINT64CONST(1) << ID_BITS) - 1)
#define ID_MUL		UINT64CONST(0x9E3779B1)		/* odd: id -> position is a bijection of ID_BITS bits */
#define ULL(x)		((unsigned long long) (x))

static const SiftColSchema *
test_schema(void)
{
	static SiftColSchema *schema = NULL;
	static const struct
	{
		const char *path;
		int16		parent;
		uint8		kind;
		uint8		store;
		uint8		type;
	}			leaves[NCOLS] = {
		{"order_id", -1, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_INT8},
		{"tenant_id", -1, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_INT4},
		{"status", -1, SIFT_COLK_SCALAR, SIFT_COLS_STR, SIFT_COLT_TEXT},
		{"total", -1, SIFT_COLK_SCALAR, SIFT_COLS_F8, SIFT_COLT_FLOAT8},
		{"weight", -1, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLT_FLOAT4},
		{"items", -1, SIFT_COLK_GROUP, SIFT_COLS_INT, SIFT_COLT_INT4},
		{"items[].category", 5, SIFT_COLK_SCALAR, SIFT_COLS_STR, SIFT_COLT_TEXT},
		{"items[].sku", 5, SIFT_COLK_SCALAR, SIFT_COLS_STR, SIFT_COLT_TEXT},
		{"items[].qty", 5, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_INT4},
		{"items[].price", 5, SIFT_COLK_SCALAR, SIFT_COLS_F8, SIFT_COLT_FLOAT8},
	};

	if (schema == NULL)
	{
		SiftColDef	defs[NCOLS] = {0};

		for (int i = 0; i < NCOLS; i++)
			defs[i] = (SiftColDef) {i, leaves[i].parent, leaves[i].kind, leaves[i].store, 0, i + 1, leaves[i].type, leaves[i].path};
		schema = sift_cschema_create(TopMemoryContext, defs, NCOLS);
	}
	return schema;
}

static ItemPointerData
tid_of(uint64 id)
{
	uint64		pos = (id * ID_MUL) & ID_MASK;
	ItemPointerData tid;

	ItemPointerSet(&tid, pos >> 7, (pos & 127) + 1);
	return tid;
}

/* The inverse of tid_of: multiplication by the inverse of ID_MUL modulo 2^ID_BITS (Newton's iteration) */
static uint64
id_of(const ItemPointerData *tid)
{
	uint64		pos = ((uint64) ItemPointerGetBlockNumberNoCheck(tid) << 7) | (ItemPointerGetOffsetNumberNoCheck(tid) - 1),
				inv = ID_MUL;

	for (int i = 0; i < 5; i++)
		inv *= 2 - ID_MUL * inv;
	return (pos * inv) & ID_MASK;
}

typedef struct TestRow
{
	SiftColRow	row;
	SiftColValue val[NCOLS];
	SiftColValue *elem[NCOLS];
} TestRow;

static bool small_rows;

static void
gen_str(pg_prng_state *st, SiftColValue *v, bool vocab)
{
	static const char *const words[] = {"open", "paid", "shipped", "returned", "grocery", "toys", "garden"};
	uint64		r = pg_prng_uint64_range(st, 0, 99);

	if (vocab && r < 80)
	{
		const char *w = words[pg_prng_uint64_range(st, 0, lengthof(words) - 1)];

		v->v.s = w;
		v->len = strlen(w);
		return;
	}
	v->len = small_rows ? (r < 10 ? 0 : pg_prng_uint64_range(st, 1, 24)) : r < 2 ? SIFT_COL_DICT_MAX_ENTRY : r < 4 ? pg_prng_uint64_range(st, 256, 20000) : r < 10 ? 0 : pg_prng_uint64_range(st, 1, 24);
	v->v.s = palloc(v->len + 1);
	for (uint32 i = 0; i < v->len; i++)
		((char *) v->v.s)[i] = pg_prng_uint64_range(st, 0, 255);
}

static void
gen_double(pg_prng_state *st, double *f)
{
	switch (pg_prng_uint64_range(st, 0, 19))
	{
		case 0:
			*f = get_float8_nan();
			break;
		case 1:
			*f = -0.0;
			break;
		case 2:
			*f = pg_prng_bool(st) ? get_float8_infinity() : -get_float8_infinity();
			break;
		default:
			*f = (pg_prng_double(st) - 0.5) * 1e6;
	}
}

static void
gen_int(pg_prng_state *st, int64 *i)
{
	switch (pg_prng_uint64_range(st, 0, 19))
	{
		case 0:
			*i = PG_INT64_MIN;
			break;
		case 1:
			*i = PG_INT64_MAX;
			break;
		case 2:
		case 3:
			*i = (int64) pg_prng_uint64(st);
			break;
		default:
			*i = (int64) pg_prng_uint64_range(st, 0, 2000) - 1000;
	}
}

/* A value of a leaf: NULL 8%, an overflow 2% */
static void
gen_value(pg_prng_state *st, const SiftColDef *def, SiftColValue *v)
{
	uint64		r = pg_prng_uint64_range(st, 0, 99);

	*v = (SiftColValue) {0};
	if (r < 10)
	{
		v->isnull = true;
		v->overflow = r < 2;
		return;
	}
	switch (def->store)
	{
		case SIFT_COLS_INT:
			gen_int(st, &v->v.i);
			break;
		case SIFT_COLS_F4:
			{
				double		f;

				gen_double(st, &f);
				v->v.f = (float4) f;
				break;
			}
		case SIFT_COLS_F8:
			gen_double(st, &v->v.f);
			break;
		case SIFT_COLS_STR:
			gen_str(st, v, def->id == 2 || def->id == 6);
			break;
	}
}

/* Row id of the seed, in CurrentMemoryContext */
static void
gen_row(uint64 seed, uint64 id, TestRow *t)
{
	const SiftColSchema *s = test_schema();
	pg_prng_state st;
	SiftColValue *items = &t->val[5];

	pg_prng_seed(&st, seed * UINT64CONST(0x9E3779B97F4A7C15) + id);
	memset(t, 0, sizeof(*t));
	t->row = (SiftColRow) {tid_of(id), NCOLS, t->val, t->elem};
	for (int c = 1; c < NCOLS; c++)
		if (s->cols[c].parent < 0 && c != 5)
			gen_value(&st, &s->cols[c], &t->val[c]);
	t->val[0].v.i = id;
	if (small_rows && !t->val[1].isnull)
		t->val[1].v.i = id;
	*items = (SiftColValue) {0};
	if (id % 1000 == 999)
		items->v.i = 600 + pg_prng_uint64_range(&st, 0, 2400);
	else if (pg_prng_uint64_range(&st, 0, 9) == 0)
	{
		items->isnull = true;
		items->overflow = pg_prng_bool(&st);
	}
	else
		items->v.i = pg_prng_uint64_range(&st, 0, 5);
	for (int c = 6; c < NCOLS && !items->isnull; c++)
	{
		t->elem[c] = palloc(Max(items->v.i, 1) * sizeof(SiftColValue));
		for (int64 j = 0; j < items->v.i; j++)
			gen_value(&st, &s->cols[c], &t->elem[c][j]);
	}
}

static void
differs(const char *what, uint64 id, int leaf, int64 j)
{
	elog(ERROR, "row %llu differs from its generator: %s of leaf %d element %lld", ULL(id), what, leaf, (long long) j);
}

static void
same_value(const SiftColDef *def, const SiftColValue *got, const SiftColValue *want, uint64 id, int64 j, bool exact)
{
	if (got->isnull != want->isnull || got->overflow != want->overflow)
		differs("null or overflow flag", id, def->id, j);
	if (want->isnull)
		return;
	if (def->kind == SIFT_COLK_GROUP || def->store == SIFT_COLS_INT)
	{
		if (got->v.i != want->v.i)
			differs("integer", id, def->id, j);
	}
	else if (def->store == SIFT_COLS_STR)
	{
		if (got->len != want->len || memcmp(got->v.s, want->v.s, want->len) != 0)
			differs("string", id, def->id, j);
	}
	else if (exact ? memcmp(&got->v.f, &want->v.f, sizeof(double)) != 0 : sift_col_f8_key(got->v.f) != sift_col_f8_key(want->v.f))
		differs("float", id, def->id, j);
}

/*
 * A row read back against its generator: the TID, every value, every element; returns its id. A float read from a batch is the one of its
 * order key (-0 is +0, every NaN one NaN), a record keeps its bits.
 */
static uint64
check_row(uint64 seed, const SiftColRow *got, bool exact)
{
	static MemoryContext check_cxt = NULL;
	const SiftColSchema *s = test_schema();
	uint64		id = got->val[0].v.i;
	MemoryContext old;
	TestRow    *want;

	if (check_cxt == NULL)
		check_cxt = AllocSetContextCreate(TopMemoryContext, "test row check", ALLOCSET_DEFAULT_SIZES);
	MemoryContextReset(check_cxt);
	old = MemoryContextSwitchTo(check_cxt);
	want = palloc(sizeof(TestRow));
	gen_row(seed, id, want);
	if (got->ncols != NCOLS || !ItemPointerEquals((ItemPointer) &got->tid, &want->row.tid))
		differs("tid", id, 0, 0);
	for (int c = 0; c < NCOLS; c++)
	{
		const SiftColDef *def = &s->cols[c];
		const SiftColValue *parent = def->parent < 0 ? NULL : &want->val[def->parent];

		if (parent == NULL)
			same_value(def, &got->val[c], &want->val[c], id, 0, exact);
		else
			for (int64 j = 0; !parent->isnull && j < parent->v.i; j++)
				same_value(def, &got->elem[c][j], &want->elem[c][j], id, j, exact);
	}
	MemoryContextSwitchTo(old);
	return id;
}

static const char *
kind_name(SiftSegKind kind)
{
	return kind == SIFT_SEG_WBUF_OPEN ? "active" : kind == SIFT_SEG_WBUF_SEALED ? "sealed" : "immutable";
}

/* The write buffers of the directory now, in directory order */
static SiftDirSnapshot *
read_dir(Relation index)
{
	SiftDirSnapshot *snap;

	snap = sift_dir_read(index);
	return snap;
}

static void
set_hash(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg)
{
	meta->analyzer_hash = *(uint32 *) arg;
}

/* (index regclass, hash_xor int4 DEFAULT 0): the index now carries the test schema's hash (xor hash_xor: a stale definition) */
Datum
sift_test_col_wbuf_prepare(PG_FUNCTION_ARGS)
{
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), RowExclusiveLock);
	uint32		hash = test_schema()->hash ^ (uint32) PG_GETARG_INT32(1);

	sift_test_wbuf_key_leaf = PG_GETARG_INT32(2);
	small_rows = PG_GETARG_BOOL(3);
	sift_dir_update(index, &(SiftDirChange) {.fn = set_hash,.arg = &hash,.extra = InvalidBuffer});
	relation_close(index, RowExclusiveLock);
	PG_RETURN_INT64(test_schema()->hash);
}

/* (kb int4): the write buffer limit the appends use */
/*
 * Locks the tails of up to six lanes from this backend's own, so that the next append has to take another lane; refreshes the hint's tails.
 * Sessions doing this at once would wait for each other's tails.
 */
static int
lock_busy(Relation index, SiftCWbufHint *hint, uint64 rnd, Buffer *bufs)
{
	SiftDirSnapshot *snap = read_dir(index);
	int			n = 0;

	for (int i = 0; i < snap->nsegs; i++)
	{
		SiftWbufHeaderData hdr;

		if (snap->segs[i].kind != SIFT_SEG_WBUF_OPEN)
			continue;
		sift_lane_read_header(index, &snap->segs[i], &hdr);
		if (hint->gen != snap->segs[i].gen)
			hint->gen = 0;
		for (int l = 0; l < SIFT_LANES; l++)
			hint->tail[l] = hdr.lanes[l].tail;
		for (int k = 0; hint->gen != 0 && k < rnd % 7; k++)
		{
			bufs[n] = sift_lane_read_locked(index, hdr.lanes[((uint32) MyProcNumber + k) % SIFT_LANES].tail, BUFFER_LOCK_EXCLUSIVE);
			n++;
		}
	}
	sift_dir_free(snap);
	return n;
}

/*
 * (index regclass, seed int8, first int4, n int4, busy bool DEFAULT false): appends rows first .. first + n - 1, with the backend's hint kept
 * across them; busy makes most appends meet locked lane tails. Returns how many appends reported the segment as full.
 */
Datum
sift_test_col_wbuf_append(PG_FUNCTION_ARGS)
{
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), RowExclusiveLock);
	uint64		seed = PG_GETARG_INT64(1);
	int64		first = PG_GETARG_INT32(2),
				n = PG_GETARG_INT32(3);
	bool		busy = PG_GETARG_BOOL(4);
	SiftCWbufHint hint = {0};
	MemoryContext old = CurrentMemoryContext,
				rowcxt = AllocSetContextCreate(CurrentMemoryContext, "test row", ALLOCSET_DEFAULT_SIZES);
	int64		crossed = 0;

	for (int64 id = first; id < first + n; id++)
	{
		Buffer		bufs[7];
		int			nbusy = 0;
		TestRow    *t;

		MemoryContextReset(rowcxt);
		MemoryContextSwitchTo(rowcxt);
		t = palloc(sizeof(TestRow));
		gen_row(seed, id, t);
		if (busy)
			nbusy = lock_busy(index, &hint, pg_prng_uint64(&pg_global_prng_state), bufs);
		crossed += sift_cwbuf_append(index, &hint, test_schema(), &t->row, InvalidTransactionId, false);
		for (int k = 0; k < nbusy; k++)
			UnlockReleaseBuffer(bufs[k]);
		MemoryContextSwitchTo(old);
		CHECK_FOR_INTERRUPTS();
	}
	MemoryContextDelete(rowcxt);
	relation_close(index, RowExclusiveLock);
	PG_RETURN_INT64(crossed);
}

/* (index regclass, seed int8, id int4, fail_after int4): a big row whose append fails after fail_after page links, leaving it torn */
Datum
sift_test_col_wbuf_torn(PG_FUNCTION_ARGS)
{
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), RowExclusiveLock);
	SiftCWbufHint hint = {0};
	TestRow    *t = palloc(sizeof(TestRow));
	int64		id = PG_GETARG_INT32(2);

	if (id % 1000 != 999)
		elog(ERROR, "only the rows with id %% 1000 = 999 are big enough to be torn");
	gen_row(PG_GETARG_INT64(1), id, t);
	sift_cwbuf_fail_grow = PG_GETARG_INT32(3);
	sift_cwbuf_append(index, &hint, test_schema(), &t->row, InvalidTransactionId, false);
	sift_cwbuf_fail_grow = 0;
	relation_close(index, RowExclusiveLock);
	PG_RETURN_VOID();
}

/* (index regclass): appends a row with a 300 000 byte string: its record spans several pages */
Datum
sift_test_col_wbuf_long(PG_FUNCTION_ARGS)
{
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), RowExclusiveLock);
	SiftCWbufHint hint = {0};
	TestRow    *t = palloc(sizeof(TestRow));

	gen_row(1, 1, t);
	t->val[2] = (SiftColValue) {.v.s = palloc0(300000),.len = 300000};
	sift_cwbuf_append(index, &hint, test_schema(), &t->row, InvalidTransactionId, false);
	relation_close(index, RowExclusiveLock);
	PG_RETURN_VOID();
}

static void
put3(ReturnSetInfo *rsinfo, Datum a, Datum b, Datum c)
{
	Datum		values[3] = {a, b, c};
	bool		nulls[3] = {0};

	tuplestore_putvalues(rsinfo->setResult, rsinfo->setDesc, values, nulls);
}

/* (index regclass, seed int8) -> (gen int8, id int8, deleted bool): every record of the write buffers through the reader, each checked against its generator */
Datum
sift_test_col_wbuf_rows(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsinfo = (ReturnSetInfo *) fcinfo->resultinfo;
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), AccessShareLock);
	uint64		seed = PG_GETARG_INT64(1);
	SiftDirSnapshot *snap;

	InitMaterializedSRF(fcinfo, 0);
	snap = read_dir(index);
	for (int i = 0; i < snap->nsegs; i++)
	{
		SiftCWbufReader *r;
		SiftColRow	row;
		bool		deleted;

		if (!sift_seg_is_wbuf(&snap->segs[i]))
			continue;
		r = sift_cwbuf_open(index, &snap->segs[i], test_schema(), CurrentMemoryContext);
		while (sift_cwbuf_next(r, &row, &deleted))
			put3(rsinfo, Int64GetDatum(snap->segs[i].gen), Int64GetDatum(check_row(seed, &row, true)), BoolGetDatum(deleted));
		sift_cwbuf_close(r);
	}
	relation_close(index, AccessShareLock);
	return (Datum) 0;
}

/*
 * (index regclass, seed int8, shared bool) -> (gen int8, sb int8, id int8): the live rows of every write buffer as batches, kept by the backend for the next
 * read when shared. The batches ascend by superblock, their keys ascend and belong to it, and every row is checked against its generator.
 */
Datum
sift_test_col_wbuf_batches(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsinfo = (ReturnSetInfo *) fcinfo->resultinfo;
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), AccessShareLock);
	uint64		seed = PG_GETARG_INT64(1);
	bool		shared = PG_GETARG_BOOL(2);
	int64		dirver = PG_GETARG_INT64(3);
	SiftDirSnapshot *snap;

	InitMaterializedSRF(fcinfo, 0);
	snap = read_dir(index);
	for (int i = 0; i < snap->nsegs; i++)
	{
		int			nb;
		SiftColBatch **batches;
		SiftColRow	row = {0};

		if (!sift_seg_is_wbuf(&snap->segs[i]))
			continue;
		batches = shared ? sift_cwbuf_batches_shared(index, &snap->segs[i], test_schema(), dirver < 0 ? snap->version : (uint32) dirver, CurrentMemoryContext, &nb, NULL, NULL) :
			sift_cwbuf_batches(index, &snap->segs[i], test_schema(), CurrentMemoryContext, &nb, NULL);
		for (int k = 0; k < nb; k++)
		{
			SiftColBatch *b = batches[k];

			if (k > 0 && b->sb <= batches[k - 1]->sb)
				elog(ERROR, "batches of segment %llu do not ascend by superblock", ULL(snap->segs[i].gen));
			for (uint32 x = 0; x < b->nrows; x++)
			{
				if (x > 0 && b->keys[x] <= b->keys[x - 1])
					elog(ERROR, "keys of a batch of segment %llu do not ascend", ULL(snap->segs[i].gen));
				if (sift_block_sb(sift_key_block(b->keys[x])) != b->sb)
					elog(ERROR, "a key of superblock %u in a batch of superblock %u", sift_block_sb(sift_key_block(b->keys[x])), b->sb);
				if (sift_cbatch_dead(b, x))
					continue;
				sift_cbatch_row(b, x, &row);
				put3(rsinfo, Int64GetDatum(snap->segs[i].gen), Int64GetDatum(b->sb), Int64GetDatum(check_row(seed, &row, false)));
			}
		}
	}
	relation_close(index, AccessShareLock);
	return (Datum) 0;
}

/*
 * (index regclass, seed int8, lo int8, hi int8, cold bool) -> (gen int8, id int8, key int8, unknown bool, partial bool): the live rows of every write buffer as a scan that asks for the keys lo to hi reads them
 * (sift_cwbuf_batches_keys; NULL lo and hi ask for every row), each checked against its generator; key is the value of the key leaf of the row (NULL: a NULL or an overflow value, the second the one unknown says), partial says
 * whether the batches are those of the pages that meet the keys. The set of a partial read holds every row with a key in the range. cold: this backend has read no buffer for keys before.
 */
Datum
sift_test_col_wbuf_keyed(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsinfo = (ReturnSetInfo *) fcinfo->resultinfo;
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), AccessShareLock);
	uint64		seed = PG_GETARG_INT64(1);
	SiftCWbufKeys keys = {.leaf = sift_cwbuf_key_leaf(index)};
	bool		any = !PG_ARGISNULL(2) && !PG_ARGISNULL(3);
	SiftDirSnapshot *snap;

	if (any)
	{
		keys.lo = PG_GETARG_INT64(2);
		keys.hi = PG_GETARG_INT64(3);
	}
	if (PG_GETARG_BOOL(4))
		sift_cwbuf_key_reads_reset();
	InitMaterializedSRF(fcinfo, 0);
	snap = read_dir(index);
	for (int i = 0; i < snap->nsegs; i++)
	{
		int			nb;
		bool		partial;
		SiftColBatch **batches;
		SiftColRow	row = {0};

		if (!sift_seg_is_wbuf(&snap->segs[i]))
			continue;
		batches = sift_cwbuf_batches_keys(index, &snap->segs[i], test_schema(), snap->version, any ? &keys : NULL, CurrentMemoryContext, &nb, NULL, NULL, &partial);
		for (int k = 0; k < nb; k++)
			for (uint32 x = 0; x < batches[k]->nrows; x++)
			{
				Datum		values[5];
				bool		nulls[5] = {0};

				if (sift_cbatch_dead(batches[k], x))
					continue;
				sift_cbatch_row(batches[k], x, &row);
				values[0] = Int64GetDatum(snap->segs[i].gen);
				values[1] = Int64GetDatum(check_row(seed, &row, false));
				values[2] = Int64GetDatum(row.val[keys.leaf].v.i);
				nulls[2] = row.val[keys.leaf].isnull;
				values[3] = BoolGetDatum(row.val[keys.leaf].overflow);
				values[4] = BoolGetDatum(partial);
				tuplestore_putvalues(rsinfo->setResult, rsinfo->setDesc, values, nulls);
			}
	}
	relation_close(index, AccessShareLock);
	return (Datum) 0;
}

/*
 * (index regclass) -> (gen int8, blk int8, nrecs int4, flags int4, leaf int4, kmin int8, kmax int8): the data pages of every write buffer, the head of the pages of a buffer of
 * format SIFT_COL_FORMAT_WBUFKEY with the leaf its range is of (-1: none yet) and the range (NULL: none); flags are the SIFT_WBUFPAGE_* bits
 */
Datum
sift_test_col_wbuf_pages(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsinfo = (ReturnSetInfo *) fcinfo->resultinfo;
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), AccessShareLock);
	SiftDirSnapshot *snap;

	InitMaterializedSRF(fcinfo, 0);
	snap = read_dir(index);
	for (int i = 0; i < snap->nsegs; i++)
	{
		int			nb;
		BlockNumber *blks;

		if (!sift_seg_is_wbuf(&snap->segs[i]))
			continue;
		blks = sift_lane_blocks(index, &snap->segs[i], &nb);
		for (int k = 0; k < nb; k++)
		{
			Buffer		buf = sift_lane_read_locked(index, blks[k], BUFFER_LOCK_SHARE);
			const SiftColPageHead *h = SiftColPageKeys(BufferGetPage(buf));
			bool		keyed = snap->segs[i].format >= SIFT_COL_FORMAT_WBUFKEY;
			Datum		values[7];
			bool		nulls[7] = {0};

			values[0] = Int64GetDatum(snap->segs[i].gen);
			values[1] = Int64GetDatum(blks[k]);
			values[2] = Int32GetDatum(h->lane.nrecs);
			values[3] = Int32GetDatum(h->lane.flags);
			values[4] = Int32GetDatum(keyed ? (int) ((h->lane.flags & SIFT_WBUFPAGE_LEAF_MASK) >> SIFT_WBUFPAGE_LEAF_SHIFT) - 1 : -1);
			values[5] = Int64GetDatum(h->kmin);
			values[6] = Int64GetDatum(h->kmax);
			nulls[4] = !keyed;
			nulls[5] = nulls[6] = !keyed || !(h->lane.flags & SIFT_WBUFPAGE_KEYS);
			tuplestore_putvalues(rsinfo->setResult, rsinfo->setDesc, values, nulls);
			UnlockReleaseBuffer(buf);
		}
		pfree(blks);
	}
	relation_close(index, AccessShareLock);
	return (Datum) 0;
}

/* (index regclass): the directory version a scan that opens now reads */
Datum
sift_test_col_dir_version(PG_FUNCTION_ARGS)
{
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), AccessShareLock);
	int64		version = read_dir(index)->version;

	relation_close(index, AccessShareLock);
	PG_RETURN_INT64(version);
}

/* (): the units a scan of this backend made of a batch of the write buffer (a kept batch keeps its unit until it changes) */
Datum
sift_test_col_mem_encodes(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT64((int64) sift_col_mem_encodes);
}

/* (): the kept orders of the write buffers: reads that found the order as it was, extended it, made it, and orders dropped, in this backend */
Datum
sift_test_col_gkept_stats(PG_FUNCTION_ARGS)
{
	TupleDesc	tupdesc;
	Datum		values[4];
	bool		nulls[4] = {false};

	if (get_call_result_type(fcinfo, NULL, &tupdesc) != TYPEFUNC_COMPOSITE)
		elog(ERROR, "return type must be a row type");	/* check-errors: allow */
	for (int i = 0; i < 4; i++)
		values[i] = Int64GetDatum((int64) sift_col_gkept_stat[i]);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, values, nulls)));
}

/* (): the kept lists of dead rows of the units of the segments: lists found as they were, lists made, the entries the cut of an OFFSET took off, the dictionary blocks decompressed, in this backend */
Datum
sift_test_col_gdead_stats(PG_FUNCTION_ARGS)
{
	TupleDesc	tupdesc;
	Datum		values[4];
	bool		nulls[4] = {false};

	if (get_call_result_type(fcinfo, NULL, &tupdesc) != TYPEFUNC_COMPOSITE)
		elog(ERROR, "return type must be a row type");	/* check-errors: allow */
	for (int i = 0; i < 3; i++)
		values[i] = Int64GetDatum((int64) sift_col_gdead_stat[i]);
	values[3] = Int64GetDatum((int64) sift_cseg_dict_blocks);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, values, nulls)));
}

typedef struct DeleteState
{
	int32		modulus;
} DeleteState;

static bool
dead_every(ItemPointer tid, void *state)
{
	return id_of(tid) % ((DeleteState *) state)->modulus == 0;
}

/* (index regclass, modulus int4): VACUUM's pass over the write buffers; the rows with id % modulus = 0 are dead. Returns the rows flagged. */
Datum
sift_test_col_wbuf_delete(PG_FUNCTION_ARGS)
{
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), RowExclusiveLock);
	DeleteState state = {PG_GETARG_INT32(1)};
	IndexBulkDeleteResult stats = {0};
	SiftDirSnapshot *snap;
	int64		removed = 0;

	LockPage(index, SIFT_MAINT_LOCK_BLKNO, ExclusiveLock);
	snap = read_dir(index);
	for (int i = 0; i < snap->nsegs; i++)
		if (sift_seg_is_wbuf(&snap->segs[i]))
			removed += sift_cwbuf_bulkdelete(index, &snap->segs[i], test_schema(), dead_every, &state, &stats);
	/* as sift_mops_bulkdelete: the readers that keep batches find out by the version */
	if (removed > 0)
		sift_dir_update(index, &(SiftDirChange) {.extra = InvalidBuffer});
	UnlockPage(index, SIFT_MAINT_LOCK_BLKNO, ExclusiveLock);
	relation_close(index, RowExclusiveLock);
	PG_RETURN_INT64(removed);
}

/* (index regclass, key int4): holds the maintenance lock as an inserter does while it promotes, until the test lets go of advisory lock (0x51F7, key) */
Datum
sift_test_col_hold_maint(PG_FUNCTION_ARGS)
{
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), RowExclusiveLock);

	LockPage(index, SIFT_MAINT_LOCK_BLKNO, ExclusiveLock);
	sift_test_wait(PG_GETARG_INT32(1));
	UnlockPage(index, SIFT_MAINT_LOCK_BLKNO, ExclusiveLock);
	relation_close(index, RowExclusiveLock);
	PG_RETURN_VOID();
}

/* (index regclass, force bool): sift_cwbuf_seal; the sealed generation or 0 */
Datum
sift_test_col_wbuf_seal(PG_FUNCTION_ARGS)
{
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), RowExclusiveLock);
	uint64		gen = sift_cwbuf_seal(index, PG_GETARG_BOOL(1));

	relation_close(index, RowExclusiveLock);
	PG_RETURN_INT64(gen);
}

/* The lanes of the segment that hold at least one record */
static int
lanes_used(Relation index, const SiftSegEntry *e)
{
	SiftWbufHeaderData hdr;
	int			used = 0;

	sift_lane_read_header(index, e, &hdr);
	for (int l = 0; l < SIFT_LANES; l++)
	{
		bool		any = false;

		for (BlockNumber blk = hdr.lanes[l].head; BlockNumberIsValid(blk);)
		{
			Buffer		buf = sift_lane_read_locked(index, blk, BUFFER_LOCK_SHARE);

			any |= SiftLaneHead(BufferGetPage(buf))->nrecs > 0;
			blk = SiftLaneHead(BufferGetPage(buf))->next;
			UnlockReleaseBuffer(buf);
		}
		used += any;
	}
	return used;
}

/*
 * (index regclass) -> (gen, kind, nrows, npages, live, extents, lanes): the write buffers; live is sift_cwbuf_verify's, extents the blocks
 * sift_cwbuf_pages reports, lanes the lanes holding records
 */
Datum
sift_test_col_wbuf_segments(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsinfo = (ReturnSetInfo *) fcinfo->resultinfo;
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), AccessShareLock);
	SiftDirSnapshot *snap;

	InitMaterializedSRF(fcinfo, 0);
	snap = read_dir(index);
	for (int i = 0; i < snap->nsegs; i++)
	{
		const SiftSegEntry *e = &snap->segs[i];
		uint64		nrows,
					npages;
		int			next;
		SiftExtent *ext;
		int64		blocks = 0;
		Datum		values[7];
		bool		nulls[7] = {0};

		if (!sift_seg_is_wbuf(e))
			continue;
		sift_cwbuf_summary(index, e, &nrows, &npages);
		ext = sift_cwbuf_pages(index, e, &next);
		for (int k = 0; k < next; k++)
			blocks += ext[k].nblocks;
		values[0] = Int64GetDatum(e->gen);
		values[1] = CStringGetTextDatum(kind_name(e->kind));
		values[2] = Int64GetDatum(nrows);
		values[3] = Int64GetDatum(npages);
		values[4] = Int64GetDatum(sift_cwbuf_verify(index, e, test_schema()));
		values[5] = Int64GetDatum(blocks);
		values[6] = Int32GetDatum(lanes_used(index, e));
		tuplestore_putvalues(rsinfo->setResult, rsinfo->setDesc, values, nulls);
	}
	relation_close(index, AccessShareLock);
	return (Datum) 0;
}

/*
 * (index regclass) -> (decoded, nrows, due): for a sift_col index, the rows the backends of the server decoded from its open write buffer, the rows the buffer holds
 * and whether maint_wbuf_read_due asks for its promotion
 */
Datum
sift_test_col_wbuf_reads(PG_FUNCTION_ARGS)
{
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), AccessShareLock);
	SiftDirSnapshot *snap = read_dir(index);
	TupleDesc	tupdesc;
	Datum		values[3] = {0, 0, 0};
	bool		nulls[3] = {false};

	if (get_call_result_type(fcinfo, NULL, &tupdesc) != TYPEFUNC_COMPOSITE)
		elog(ERROR, "return type must be a row type");	/* check-errors: allow */
	for (int i = 0; i < snap->nsegs; i++)
		if (snap->segs[i].kind == SIFT_SEG_WBUF_OPEN)
		{
			uint64		nrows,
						npages;

			sift_cwbuf_summary(index, &snap->segs[i], &nrows, &npages);
			values[0] = Int64GetDatum(sift_cwbuf_decoded(index, &snap->meta, snap->segs[i].gen));
			values[1] = Int64GetDatum(nrows);
		}
	values[2] = BoolGetDatum(maint_wbuf_read_due(index));
	index_close(index, AccessShareLock);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, values, nulls)));
}

/* (n int): the arena slots that can be taken, from the next row on */
Datum
sift_test_arena_slots(PG_FUNCTION_ARGS)
{
	wbuf_arena_test_slots(PG_GETARG_INT32(0));
	PG_RETURN_VOID();
}

/* (): gives back the arena slots of this database whose buffer is gone, as the next row that finds no slot does (and asks the oldest buffer back when there are none) */
Datum
sift_test_arena_gc(PG_FUNCTION_ARGS)
{
	sift_cwbuf_arena_gc();
	PG_RETURN_VOID();
}

/* (index regclass): the format of the directory entry of the open write buffer, 0 when there is none */
Datum
sift_test_wbuf_format(PG_FUNCTION_ARGS)
{
	Relation	index = sift_test_open_col_f1(PG_GETARG_OID(0), AccessShareLock);
	SiftDirSnapshot *snap = read_dir(index);
	int			format = 0;

	for (int i = 0; i < snap->nsegs; i++)
		if (snap->segs[i].kind == SIFT_SEG_WBUF_OPEN)
			format = snap->segs[i].format;
	index_close(index, AccessShareLock);
	PG_RETURN_INT32(format);
}

/* (): rows, allocated bytes, bytes in use, bytes of records and whether it is kept, of the set the last shared read of this backend used */
Datum
sift_test_col_set_stats(PG_FUNCTION_ARGS)
{
	TupleDesc	tupdesc;
	SiftWbufSetStats st;
	Datum		v[6];
	bool		nul[6] = {0};

	if (get_call_result_type(fcinfo, NULL, &tupdesc) != TYPEFUNC_COMPOSITE)
		elog(ERROR, "return type must be a row type");
	sift_cwbuf_last_set(&st);
	v[0] = Int64GetDatum(st.rows);
	v[1] = Int64GetDatum(st.allocated);
	v[2] = Int64GetDatum(st.consumed);
	v[3] = Int64GetDatum(st.recbytes);
	v[4] = BoolGetDatum(st.kept);
	v[5] = Int64GetDatum(st.batches);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, v, nul)));
}

#endif							/* SIFT_TESTING */

