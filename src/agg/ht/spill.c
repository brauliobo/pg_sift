/*
 * agg/ht/spill.c - the spill of agg/ht/spill.h.
 */
#include "core/host.h"

#include "access/tupdesc.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "storage/buffile.h"
#include "utils/tuplesort.h"

#include "agg/bytes.h"
#include "agg/ht/spill.h"
#include "core/hash.h"
#include "core/memtrack.h"

/* One level of partitions, selected by the hash bits at the level's shift. */
typedef struct SpillSet
{
	uint8		depth;
	uint32		nparts;
	uint32		stage_bytes;
	uint64		parent_records;
	uint64		records[SIFT_SPILL_PARTS];
	BufFile    *files[SIFT_SPILL_PARTS];
	uint8	   *stage[SIFT_SPILL_PARTS];
	uint32		used[SIFT_SPILL_PARTS];
	bool		sealed;
} SpillSet;

/* the records of a partition that the levels cannot make smaller, sorted by hash: they come back a run of one hash at a time, in the memory of the budget */
typedef struct SortRun
{
	Tuplesortstate *sort;
	TupleDesc	desc;
	TupleTableSlot *put;
	TupleTableSlot *get;
	const SiftRadixShape *shape;
	SiftRecBuf	key;
	SiftRecBuf	value;
	SiftRecBuf	datum;			/* the record as the bytea that is sorted */
	bool		pending;		/* the record in the iterator's buffer is the first of the next table */
} SortRun;

struct SiftGroupSpill
{
	const SiftRadixShape *shape;
	MemoryContext cxt;
	SpillSet	top;
	SpillSet   *open[SIFT_SPILL_MAX_DEPTH + 1];	/* the levels below that a scan has files of, so that an error in it leaves none open */
	SortRun    *run;			/* the sort of the partition in hand, if the levels did not make it fit */
	SiftRecBuf	rec;
	uint64		bytes;
	uint32		puts;
};

#define PART_BITS	5
StaticAssertDecl((1 << PART_BITS) == SIFT_SPILL_PARTS, "the partition bits are those of the partitions");

/* the bits of the hash the first levels partition by: the top ones (those of SIFT_HASH_RADIX), then ones neither the slot probe (0..31), the salt (48..54) nor the radix (56..63) of the table use; the levels below mix the hash again */
static const uint8 LEVEL_SHIFT[] = {64 - PART_BITS, 37, 32, 42};

static inline uint32
part_of(uint64 hash, const SpillSet *ss)
{
	const uint32 depth = ss->depth;
	const uint64 bits = depth < lengthof(LEVEL_SHIFT) ? hash >> LEVEL_SHIFT[depth] : sift_fmix64(hash + depth * SIFT_FIB64);

	return (uint32) bits & (ss->nparts - 1);
}

/* MEM[MEM-AGG-11]: Top-level stage and BufFile buffers share the grouping sets' budget.
 * At a deeper level only the partition being read can open another set of spill files. */
static void
set_init(SpillSet *ss, uint32 depth, uint32 nparts, uint32 stage_bytes)
{
	memset(ss, 0, sizeof(*ss));
	ss->depth = (uint8) depth;
	ss->nparts = nparts;
	ss->stage_bytes = stage_bytes;
}

static void
stage_flush(SpillSet *ss, uint32 p, uint64 *bytes)
{
	if (ss->used[p] == 0)
		return;
	if (ss->files[p] == NULL)
		ss->files[p] = BufFileCreateTemp(false);
	BufFileWrite(ss->files[p], ss->stage[p], ss->used[p]);
	*bytes += ss->used[p];
	ss->used[p] = 0;
}

static void
set_put(SpillSet *ss, uint64 hash, const uint8 *rec, uint32 len, uint64 *bytes)
{
	const uint32 p = part_of(hash, ss);

	Assert(!ss->sealed);
	ss->records[p]++;
	if (len > ss->stage_bytes)
	{
		stage_flush(ss, p, bytes);
		if (ss->files[p] == NULL)
			ss->files[p] = BufFileCreateTemp(false);
		BufFileWrite(ss->files[p], rec, len);
		*bytes += len;
		return;
	}
	if (ss->used[p] + len > ss->stage_bytes)
		stage_flush(ss, p, bytes);
	if (ss->stage[p] == NULL)
		ss->stage[p] = palloc(ss->stage_bytes);
	memcpy(ss->stage[p] + ss->used[p], rec, len);
	ss->used[p] += len;
}

static void
set_flush(SpillSet *ss, uint64 *bytes)
{
	for (uint32 p = 0; p < ss->nparts; p++)
	{
		stage_flush(ss, p, bytes);
		if (ss->stage[p] != NULL)
		{
			pfree(ss->stage[p]);
			ss->stage[p] = NULL;
		}
	}
}

static void
set_seal(SpillSet *ss, uint64 *bytes)
{
	set_flush(ss, bytes);
	ss->sealed = true;
}

static void
set_free(SpillSet *ss)
{
	for (uint32 p = 0; p < ss->nparts; p++)
	{
		if (ss->files[p] != NULL)
			BufFileClose(ss->files[p]);
		if (ss->stage[p] != NULL)
			pfree(ss->stage[p]);
	}
}

SiftGroupSpill *
sift_gspill_new(const SiftRadixShape *shape, uint64 buffer_budget)
{
	const uint32 stage_bytes = (uint32) Min(SIFT_SPILL_STAGE_BYTES, Max(buffer_budget / 2, 1024));
	const uint64 per_partition = (uint64) stage_bytes + BLCKSZ;
	const uint32 nparts = pg_prevpower2_32((uint32) Max(1, Min(SIFT_SPILL_PARTS, buffer_budget / per_partition)));
	MemoryContext cxt = AllocSetContextCreateInternal(CurrentMemoryContext, "group spill",
													  ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, SIFT_MEM_MAX_BLOCK);
	MemoryContext old = MemoryContextSwitchTo(cxt);
	SiftGroupSpill *sp = palloc0(sizeof(SiftGroupSpill));

	sp->shape = shape;
	sp->cxt = cxt;
	set_init(&sp->top, 0, nparts, stage_bytes);
	MemoryContextSwitchTo(old);
	return sp;
}

typedef struct PutArg
{
	SpillSet   *ss;
	uint64	   *bytes;
} PutArg;

static void
put_cb(void *arg, uint64 hash, const uint8 *rec, uint32 len)
{
	PutArg	   *a = arg;

	set_put(a->ss, hash, rec, len, a->bytes);
}

void
sift_gspill_put_ht(SiftGroupSpill *sp, const SiftSaltedHT *ht)
{
	PutArg		a = {&sp->top, &sp->bytes};
	MemoryContext old = MemoryContextSwitchTo(sp->cxt);

	sift_rec_flush_ht(ht, sp->shape, &sp->rec, put_cb, &a);
	MemoryContextSwitchTo(old);
	sp->puts++;
}

void
sift_gspill_flush(SiftGroupSpill *sp)
{
	MemoryContext old = MemoryContextSwitchTo(sp->cxt);

	set_flush(&sp->top, &sp->bytes);
	MemoryContextSwitchTo(old);
}

static void
buf_fit(SiftRecBuf *buf, uint32 len)
{
	if (len <= buf->cap)
		return;
	buf->cap = Max(len, 1024);
	/* check-memory: allow single spill record buffer bounded by uint32 record length */
	buf->p = buf->p ? repalloc_huge(buf->p, buf->cap) : MemoryContextAllocHuge(CurrentMemoryContext, buf->cap);
}

/* The next record of the file into buf (grown), false at the end */
static bool
read_record(BufFile *f, SiftRecBuf *buf)
{
	uint32		len;

	buf_fit(buf, 8);
	if (BufFileReadMaybeEOF(f, buf->p, 8, true) == 0)
		return false;
	len = sift_rec_len(buf->p);
	buf_fit(buf, len);
	BufFileReadExact(f, buf->p + 8, len - 8);
	return true;
}

typedef struct Frame
{
	SpillSet   *set;
	uint32		next;
} Frame;

/* the partitions of the levels a scan is in: the explicit stack of the recursion into the levels below */
struct SiftGroupSpillIter
{
	SiftGroupSpill *sp;
	uint64		budget;
	bool		consume;
	SiftRecBuf	rec;
	Frame		stack[SIFT_SPILL_MAX_DEPTH + 1];
	int			top;
	SiftSaltedHT ht;
	bool		live;
};

static bool
over_budget(const SiftGroupSpillIter *it, const SiftRecMerge *m)
{
	const SiftRadixShape *sh = m->shape;

	return sift_ht_bytes(m->ht) + m->dist_bytes + (sh->held != NULL ? sh->held(sh) : 0) > it->budget;
}

static void
values_release(const SiftRadixShape *sh)
{
	if (sh->part_begin != NULL)
		sh->part_begin(sh);
}

static void
table_init(SiftGroupSpillIter *it)
{
	values_release(it->sp->shape);
	sift_rec_table_init(&it->ht, SIFT_HT_MIN_SLOTS, it->sp->shape);
}

/* The groups of the table left as records: neither the table nor the values its groups pointed to are needed until the next one */
static void
table_drop(SiftGroupSpillIter *it)
{
	sift_ht_destroy(&it->ht);
	values_release(it->sp->shape);
}

/* The table into the next level: its groups leave it, and the records that follow go there */
static SpillSet *
split_table(SiftGroupSpillIter *it, uint32 depth, uint64 records, uint64 *bytes)
{
	const uint64 buf_budget = Max(it->budget / 2, (uint64) 2 * (1024 + BLCKSZ));
	const uint32 stage_bytes = (uint32) Min(SIFT_SPILL_STAGE_BYTES, Max(buf_budget / 8, 1024));
	const uint64 per_partition = (uint64) stage_bytes + BLCKSZ;
	const uint32 nparts = pg_prevpower2_32((uint32) Max(2, Min(SIFT_SPILL_PARTS, buf_budget / per_partition)));
	SpillSet   *sub = palloc(sizeof(SpillSet));
	PutArg		a = {sub, bytes};

	set_init(sub, depth + 1, nparts, stage_bytes);
	sub->parent_records = records;
	it->sp->open[depth + 1] = sub;
	sift_rec_flush_ht(&it->ht, it->sp->shape, &it->rec, put_cb, &a);
	table_drop(it);
	return sub;
}

/* the sort of the records by their hash: the partition has no level left to be split by, and the groups of one hash are the most a table must hold */
static Datum
sort_bytes(SiftRecBuf *b, const void *prefix, uint32 plen, const void *bytes, uint32 len)
{
	const Size	total = (Size) VARHDRSZ + plen + len;

	if (total > MaxAllocSize)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("a spilled group record of %zu bytes is over 1 GB", (size_t) total),
						errhint("Use shorter or fewer key and aggregate columns, or raise work_mem.")));
	buf_fit(b, (uint32) total);
	SET_VARSIZE(b->p, (uint32) total);
	if (plen > 0)
		memcpy(VARDATA(b->p), prefix, plen);
	if (len > 0)
		memcpy(VARDATA(b->p) + plen, bytes, len);
	return PointerGetDatum(b->p);
}

static void
sort_put(SortRun *run, uint64 hash, const uint8 *rec, uint32 len)
{
	ExecClearTuple(run->put);
	run->put->tts_values[0] = Int64GetDatum((int64) hash);
	if (run->desc->natts == 5)
	{
		const SiftRecOrderKey k = sift_rec_order_key(run->shape, rec);

		run->put->tts_values[1] = sort_bytes(&run->key, &k.nulls, sizeof(k.nulls), k.key, k.klen);
		run->put->tts_values[2] = Int32GetDatum(k.kind);
		run->put->tts_values[3] = sort_bytes(&run->value, NULL, 0, k.value, k.vlen);
	}
	run->put->tts_values[run->desc->natts - 1] = sort_bytes(&run->datum, NULL, 0, rec, len);
	memset(run->put->tts_isnull, 0, run->desc->natts * sizeof(bool));
	ExecStoreVirtualTuple(run->put);
	tuplesort_puttupleslot(run->sort, run->put);
}

static void
sort_put_cb(void *arg, uint64 hash, const uint8 *rec, uint32 len)
{
	sort_put(arg, hash, rec, len);
}

/* The groups of the table go to a sort in the memory of the budget, and the records that follow go there */
static void
sort_begin(SiftGroupSpillIter *it)
{
	SiftGroupSpill *sp = it->sp;
	SortRun    *run = palloc0(sizeof(SortRun));
	const bool	dist = sp->shape->ext_dist_off != SIFT_HT_NO_EXT;
	const int	ncols = dist ? 5 : 2;
	AttrNumber	cols[] = {1, 2, 3, 4};
	Oid			ops[] = {Int8LessOperator, ByteaLessOperator, Int4LessOperator, ByteaLessOperator};
	Oid			coll[lengthof(cols)] = {0};
	bool		nulls_first[lengthof(cols)] = {0};

	run->shape = sp->shape;
	run->desc = CreateTemplateTupleDesc(ncols);
	TupleDescInitEntry(run->desc, 1, "hash", INT8OID, -1, 0);
	if (dist)
	{
		TupleDescInitEntry(run->desc, 2, "key", BYTEAOID, -1, 0);
		TupleDescInitEntry(run->desc, 3, "kind", INT4OID, -1, 0);
		TupleDescInitEntry(run->desc, 4, "value", BYTEAOID, -1, 0);
	}
	TupleDescInitEntry(run->desc, ncols, "rec", BYTEAOID, -1, 0);
	sift_tupdesc_finalize(run->desc);
	run->sort = tuplesort_begin_heap(run->desc, dist ? lengthof(cols) : 1, cols, ops, coll, nulls_first,
									(int) Max(it->budget / 1024, 64), NULL, TUPLESORT_NONE);
	run->put = MakeSingleTupleTableSlot(run->desc, &TTSOpsVirtual);
	run->get = MakeSingleTupleTableSlot(run->desc, &TTSOpsMinimalTuple);
	sp->run = run;
	sift_rec_flush_ht(&it->ht, sp->shape, &it->rec, sort_put_cb, run);
	table_drop(it);
}

static void
sort_end(SiftGroupSpill *sp)
{
	SortRun    *run = sp->run;

	tuplesort_end(run->sort);
	ExecDropSingleTupleTableSlot(run->put);
	ExecDropSingleTupleTableSlot(run->get);
	FreeTupleDesc(run->desc);
	if (run->datum.p)
		pfree(run->datum.p);
	if (run->key.p != NULL)
		pfree(run->key.p);
	if (run->value.p != NULL)
		pfree(run->value.p);
	pfree(run);
	sp->run = NULL;
}

/* The next record of the sort into buf (grown), false at the end */
static bool
sort_read(SortRun *run, SiftRecBuf *buf)
{
	bool		isnull;
	bytea	   *rec;

	if (!tuplesort_gettupleslot(run->sort, true, false, run->get, NULL))
		return false;
	rec = DatumGetByteaPP(slot_getattr(run->get, run->desc->natts, &isnull));
	buf_fit(buf, VARSIZE_ANY_EXHDR(rec));
	memcpy(buf->p, VARDATA_ANY(rec), VARSIZE_ANY_EXHDR(rec));
	return true;
}

static bool
same_bytes(const SiftBytes *old, const uint8 *p, uint32 len)
{
	return old->len == len && (len == 0 || memcmp(old->buf, p, len) == 0);
}

static bool
sort_load_distinct(SiftGroupSpillIter *it)
{
	SortRun    *run = it->sp->run;
	SiftRecMerge m = {.shape = it->sp->shape,.ht = &it->ht};
	SiftAggSlot64 *slot = NULL;
	SiftBytes	key;
	SiftBytes	value;
	uint64		hash = 0;
	uint64		nulls = 0;
	uint64		count = 0;
	uint32		kind = 0;

	table_init(it);
	sift_bytes_init(&key, it->sp->cxt);
	sift_bytes_init(&value, it->sp->cxt);
	while (run->pending || sort_read(run, &it->rec))
	{
		const uint64 next = sift_rec_hash(it->rec.p);
		const SiftRecOrderKey k = sift_rec_order_key(m.shape, it->rec.p);

		CHECK_FOR_INTERRUPTS();
		if (slot != NULL && (next != hash || k.nulls != nulls || !same_bytes(&key, k.key, k.klen)))
		{
			run->pending = true;
			break;
		}
		run->pending = false;
		if (slot == NULL)
		{
			hash = next;
			nulls = k.nulls;
			sift_bytes_put(&key, k.key, k.klen);
		}
		if (k.value == NULL)
			slot = sift_rec_merge_state(&m, it->rec.p);
		else if (kind != k.kind || !same_bytes(&value, k.value, k.vlen))
		{
			count++;
			kind = k.kind;
			sift_bytes_reset(&value);
			sift_bytes_put(&value, k.value, k.vlen);
		}
	}
	sift_bytes_free(&key);
	sift_bytes_free(&value);
	if (m.ext_copy != NULL)
		pfree(m.ext_copy);
	if (slot != NULL)
	{
		if (count > 0)
			sift_rec_distinct_count(&m, slot, count);
		return true;
	}
	sift_ht_destroy(&it->ht);
	sort_end(it->sp);
	return false;
}

/* The next table of the sorted records: the groups of one hash at a time into it->ht until it takes more than the budget, whose records are the same group wherever they are; false at the end of the sort */
static bool
sort_load(SiftGroupSpillIter *it)
{
	SortRun    *run = it->sp->run;
	SiftRecMerge m = {.shape = it->sp->shape,.ht = &it->ht};
	uint64		hash = 0;
	uint32		n = 0;

	table_init(it);
	while (run->pending || sort_read(run, &it->rec))
	{
		const uint64 next = sift_rec_hash(it->rec.p);

		if (n > 0 && next != hash && over_budget(it, &m))
		{
			run->pending = true;
			if (m.ext_copy != NULL)
				pfree(m.ext_copy);
			return true;
		}
		run->pending = false;
		hash = next;
		sift_rec_merge(&m, it->rec.p);
		if (++n % 64 == 0)
			CHECK_FOR_INTERRUPTS();
	}
	if (m.ext_copy != NULL)
		pfree(m.ext_copy);
	if (n > 0)
		return true;
	sift_ht_destroy(&it->ht);
	sort_end(it->sp);
	return false;
}

/* The table over its budget: its groups go to the next level of partitions, and from the last level to the sort */
static void
spill_table(SiftGroupSpillIter *it, uint32 depth, uint64 records, bool skew, SpillSet **sub, uint64 *bytes)
{
	if (depth < SIFT_SPILL_MAX_DEPTH && !skew)
		*sub = split_table(it, depth, records, bytes);
	else
		sort_begin(it);
}

/* The partition of the file into it->ht; one that takes more than the budget is split by the bits of the next level, which is then the next to read (false), or sorted at the last level */
static bool
iter_load(SiftGroupSpillIter *it, SpillSet *set, uint32 part)
{
	BufFile    *f = set->files[part];
	const uint32 depth = set->depth;
	const uint64 records = set->records[part];
	const bool	skew = depth > 0 && it->sp->shape->ext_dist_off != SIFT_HT_NO_EXT &&
		records >= set->parent_records - set->parent_records / 4;
	SiftRecMerge m = {.shape = it->sp->shape,.ht = &it->ht};
	SpillSet   *sub = NULL;
	uint64		bytes = 0,
				rec_bytes = 0;
	uint32		n = 0;

	table_init(it);
	if (BufFileSeek(f, 0, 0, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not rewind a spill file of the groups"),
						errhint("Check the free space of the temporary tablespace.")));
	while (read_record(f, &it->rec))
	{
		if (++n % 64 == 0)
			CHECK_FOR_INTERRUPTS();
		if (it->sp->run)
			sort_put(it->sp->run, sift_rec_hash(it->rec.p), it->rec.p, sift_rec_len(it->rec.p));
		else if (sub)
			set_put(sub, sift_rec_hash(it->rec.p), it->rec.p, sift_rec_len(it->rec.p), &bytes);
		else
		{
			sift_rec_merge(&m, it->rec.p);
			rec_bytes += sift_rec_len(it->rec.p);
			if ((n % 64 == 0 || rec_bytes >= 16 * 1024) && (rec_bytes = 0, over_budget(it, &m)))
				spill_table(it, depth, records, skew, &sub, &bytes);
		}
	}
	if (!sub && !it->sp->run && over_budget(it, &m))
		spill_table(it, depth, records, skew, &sub, &bytes);
	if (m.ext_copy != NULL)
		pfree(m.ext_copy);
	if (!sub && !it->sp->run)
		return true;
	if (it->sp->run)
		tuplesort_performsort(it->sp->run->sort);
	else
	{
		set_seal(sub, &bytes);
		it->stack[++it->top] = (Frame) {sub, 0};
	}
	return false;
}

SiftGroupSpillIter *
sift_gspill_iter_begin(SiftGroupSpill *sp, uint64 budget, bool consume)
{
	MemoryContext old = MemoryContextSwitchTo(sp->cxt);
	SiftGroupSpillIter *it = palloc0(sizeof(SiftGroupSpillIter));

	it->sp = sp;
	it->budget = budget;
	it->consume = consume;
	set_seal(&sp->top, &sp->bytes);
	it->stack[0] = (Frame) {&sp->top, 0};
	MemoryContextSwitchTo(old);
	return it;
}

const SiftSaltedHT *
sift_gspill_iter_next(SiftGroupSpillIter *it)
{
	SiftGroupSpill *sp = it->sp;
	MemoryContext old = MemoryContextSwitchTo(sp->cxt);
	const SiftSaltedHT *out = NULL;

	if (it->live)
		sift_ht_destroy(&it->ht);
	it->live = false;
	while (it->top >= 0 && out == NULL)
	{
		const int	at = it->top;
		SpillSet   *set = it->stack[at].set;
		uint32		p = it->stack[at].next;

		if (sp->run)
		{
			it->live = sp->shape->ext_dist_off != SIFT_HT_NO_EXT ? sort_load_distinct(it) : sort_load(it);
			out = it->live ? &it->ht : NULL;
			continue;
		}

		while (p < set->nparts && set->files[p] == NULL)
			p++;
		if (p == set->nparts)
		{
			if (at > 0)
			{
				sp->open[set->depth] = NULL;
				set_free(set);
				pfree(set);
			}
			it->top--;
			continue;
		}
		it->stack[at].next = p + 1;
		it->live = iter_load(it, set, p);
		if (it->consume || set->depth > 0)
		{
			BufFileClose(set->files[p]);
			set->files[p] = NULL;
		}
		if (it->live)
			out = &it->ht;
	}
	MemoryContextSwitchTo(old);
	return out;
}

void
sift_gspill_iter_end(SiftGroupSpillIter *it)
{
	if (it->live)
		sift_ht_destroy(&it->ht);
	if (it->sp->run)
		sort_end(it->sp);
	if (it->rec.p)
		pfree(it->rec.p);
	pfree(it);
}

uint64
sift_gspill_bytes(const SiftGroupSpill *sp)
{
	return sp->bytes;
}

uint32
sift_gspill_puts(const SiftGroupSpill *sp)
{
	return sp->puts;
}

void
sift_gspill_free(SiftGroupSpill *sp)
{
	if (sp->run)
		sort_end(sp);
	for (int d = 0; d <= SIFT_SPILL_MAX_DEPTH; d++)
		if (sp->open[d])
			set_free(sp->open[d]);
	set_free(&sp->top);
	MemoryContextDelete(sp->cxt);
}
