/*
 * agg/ht/spill.c - single-file 256-bucket partitioned group spill (agg/ht/spill.h).
 *
 * Each shared spill file appends chunks with backward links. Its reader stacks
 * their positions to replay each bucket in append order without rewriting data.
 */
#include "core/host.h"

#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "storage/buffile.h"

#include "agg/bytes.h"
#include "agg/ht/spill.h"
#include "agg/order/bsort.h"
#include "core/bounds.h"
#include "core/hash.h"
#include "core/memtrack.h"

#define PART_BITS	8
StaticAssertDecl((1 << PART_BITS) == SIFT_SPILL_PARTS, "the partition bits match SIFT_SPILL_PARTS");

#define SPILL_STAGE_MIN	(2 * BLCKSZ)

typedef struct SpillChunk
{
	int32		fn;
	uint32		len;
	int64		off;
} SpillChunk;

/* One level of partitions: per-partition BufFiles for <= 32 parts (sequential 1x reads), or one BufFile with chunk chains for > 32 */
typedef struct SpillSet
{
	uint8		depth;
	uint32		nparts;
	uint32		stage_cap;
	uint64		parent_records;
	bool		per_part;
	BufFile    *file;
	BufFile   **files;
	uint32	   *open_files;
	uint64		records[SIFT_SPILL_PARTS];
	int32		tail_fn[SIFT_SPILL_PARTS];
	off_t		tail_off[SIFT_SPILL_PARTS];
	uint8	   *stage[SIFT_SPILL_PARTS];
	uint32		used[SIFT_SPILL_PARTS];
	bool		sealed;
} SpillSet;

/* Skew fallback: external columnar block sort by hash (never PG Tuplesort) */
typedef struct SortRun
{
	SiftBlockSort *sort;
	const SiftRadixShape *shape;
	bool		dist;
	bool		pending;
} SortRun;

struct SiftGroupSpill
{
	const SiftRadixShape *shape;
	MemoryContext cxt;
	SpillSet	top;
	SpillSet   *open[SIFT_SPILL_MAX_DEPTH + 1];
	SortRun    *run;
	SiftRecBuf	rec;
	uint64		bytes;
	uint32		puts;
	uint32		open_files;
};

/* Top 8 bits at depth 0 match SIFT_HASH_RADIX(hash, 8) and SiftTwoLevelHT buckets 0..255 */
static const uint8 LEVEL_SHIFT[] = {64 - PART_BITS, 40, 32, 24};

static inline uint32
part_of(uint64 hash, const SpillSet *ss)
{
	const uint32 depth = ss->depth;
	const uint64 bits = depth < lengthof(LEVEL_SHIFT) ? hash >> LEVEL_SHIFT[depth] : sift_fmix64(hash + depth * SIFT_FIB64);

	return (uint32) bits & (ss->nparts - 1);
}

static void
set_init(SpillSet *ss, uint32 *open_files, uint32 depth, uint32 nparts, uint32 stage_cap)
{
	memset(ss, 0, sizeof(*ss));
	ss->open_files = open_files;
	ss->depth = (uint8) depth;
	ss->nparts = nparts;
	ss->stage_cap = stage_cap;
	ss->per_part = (nparts <= 32);
	if (ss->per_part)
		ss->files = palloc0(nparts * sizeof(BufFile *));
	for (uint32 p = 0; p < SIFT_SPILL_PARTS; p++)
		ss->tail_fn[p] = -1;
}

static void
write_chunk(SpillSet *ss, uint32 p, const uint8 *data, uint32 len, uint64 *bytes)
{
	const SpillChunk prev = {.fn = ss->tail_fn[p], .len = len, .off = ss->tail_off[p]};
	int			fn;
	off_t		off;

	if (len == 0)
		return;
	if (ss->file == NULL)
	{
		ss->file = BufFileCreateTemp(false);
		(*ss->open_files)++;
	}
	BufFileTell(ss->file, &fn, &off);
	BufFileWrite(ss->file, &prev, sizeof(prev));
	BufFileWrite(ss->file, data, len);
	ss->tail_fn[p] = fn;
	ss->tail_off[p] = off;
	*bytes += sizeof(prev) + len;
}

static void
stage_flush(SpillSet *ss, uint32 p, uint64 *bytes)
{
	if (ss->per_part || ss->used[p] == 0)
		return;
	write_chunk(ss, p, ss->stage[p], ss->used[p], bytes);
	ss->used[p] = 0;
}

static void
set_put_part(SpillSet *ss, uint32 p, const uint8 *rec, uint32 len, uint64 *bytes)
{
	Assert(!ss->sealed && p < ss->nparts);
	ss->records[p]++;
	if (ss->per_part)
	{
		if (ss->files[p] == NULL)
		{
			ss->files[p] = BufFileCreateTemp(false);
			(*ss->open_files)++;
		}
		BufFileWrite(ss->files[p], rec, len);
		*bytes += len;
		return;
	}
	if (len > ss->stage_cap)
	{
		stage_flush(ss, p, bytes);
		write_chunk(ss, p, rec, len, bytes);
		return;
	}
	if (ss->used[p] + len > ss->stage_cap)
		stage_flush(ss, p, bytes);
	if (ss->stage[p] == NULL)
		ss->stage[p] = palloc(ss->stage_cap);
	memcpy(ss->stage[p] + ss->used[p], rec, len);
	ss->used[p] += len;
}

static void
set_put(SpillSet *ss, uint64 hash, const uint8 *rec, uint32 len, uint64 *bytes)
{
	set_put_part(ss, part_of(hash, ss), rec, len, bytes);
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
	if (ss->files != NULL)
	{
		for (uint32 p = 0; p < ss->nparts; p++)
			if (ss->files[p] != NULL)
			{
				BufFileClose(ss->files[p]);
				(*ss->open_files)--;
			}
		pfree(ss->files);
		ss->files = NULL;
	}
	for (uint32 p = 0; p < ss->nparts; p++)
		if (ss->stage[p] != NULL)
		{
			pfree(ss->stage[p]);
			ss->stage[p] = NULL;
		}
	if (ss->file != NULL)
	{
		BufFileClose(ss->file);
		(*ss->open_files)--;
		ss->file = NULL;
	}
}

/* The exact AllocSet allocates a BufFile buffer directly, with one small block for metadata. */
#define SPILL_FILE_BYTES	((uint64) BLCKSZ + SIFT_MEM_EXACT_BLOCK)

static uint32
spill_partitions(uint64 budget)
{
	const uint64 stage_total = budget / 2;
	const uint64 staged = stage_total / SPILL_STAGE_MIN;
	/* Sequential partitions fit within the spill I/O budget (<= 32 BufFiles). */
	const uint64 files = Min((uint64) 32, budget / SPILL_FILE_BYTES);
	/* A partition's chunk chain refills a whole BufFile buffer on a distant seek. */
	const uint64 choices = staged < 64 ? files : staged;

	return pg_prevpower2_32((uint32) Max(1, Min((uint64) SIFT_SPILL_PARTS, choices)));
}

static uint32
spill_stage_cap(uint64 budget, uint32 nparts)
{
	return (uint32) Min((uint64) SIFT_SPILL_STAGE_BYTES, budget / 2 / nparts);
}

uint64
sift_gspill_buffer_bytes(uint64 budget)
{
	const uint32 nparts = spill_partitions(budget);

	return nparts <= 32 ? (uint64) nparts * SPILL_FILE_BYTES : nparts * (uint64) spill_stage_cap(budget, nparts) + SPILL_FILE_BYTES;
}

/* MEM[MEM-AGG-11]: Sequential BufFiles for <= 32 parts; one staged BufFile for 64..256. */
SiftGroupSpill *
sift_gspill_new(const SiftRadixShape *shape, uint64 buffer_budget)
{
	const uint32 nparts = spill_partitions(buffer_budget);
	const uint32 stage_cap = spill_stage_cap(buffer_budget, nparts);
	MemoryContext cxt = sift_mem_allocset_exact_create(CurrentMemoryContext, "group spill");
	MemoryContext old = MemoryContextSwitchTo(cxt);
	SiftGroupSpill *sp = palloc0(sizeof(SiftGroupSpill));

	sp->shape = shape;
	sp->cxt = cxt;
	set_init(&sp->top, &sp->open_files, 0, nparts, stage_cap);
	MemoryContextSwitchTo(old);
	return sp;
}

typedef struct PutArg
{
	SpillSet   *ss;
	uint64	   *bytes;
	int32		fixed_part;		/* >= 0: write directly into this bucket */
} PutArg;

static void
put_cb(void *arg, uint64 hash, const uint8 *rec, uint32 len)
{
	PutArg	   *a = arg;

	if (a->fixed_part >= 0)
		set_put_part(a->ss, (uint32) a->fixed_part, rec, len, a->bytes);
	else
		set_put(a->ss, hash, rec, len, a->bytes);
}

void
sift_gspill_put_ht(SiftGroupSpill *sp, const SiftSaltedHT *ht)
{
	PutArg		a = {&sp->top, &sp->bytes, -1};
	MemoryContext old = MemoryContextSwitchTo(sp->cxt);

	sift_rec_flush_ht(ht, sp->shape, &sp->rec, put_cb, &a);
	MemoryContextSwitchTo(old);
	sp->puts++;
}

void
sift_gspill_put_bucket_ht(SiftGroupSpill *sp, uint32 bucket, const SiftSaltedHT *ht)
{
	const uint32 part = bucket & (sp->top.nparts - 1);
	PutArg		a = {&sp->top, &sp->bytes, (int32) part};
	MemoryContext old = MemoryContextSwitchTo(sp->cxt);

	sift_rec_flush_ht(ht, sp->shape, &sp->rec, put_cb, &a);
	stage_flush(&sp->top, part, &sp->bytes);
	if (sp->top.stage[part] != NULL)
	{
		pfree(sp->top.stage[part]);
		sp->top.stage[part] = NULL;
	}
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

uint32
sift_gspill_nparts(const SiftGroupSpill *sp)
{
	return sp->top.nparts;
}

static void
buf_fit(SiftRecBuf *buf, uint32 len)
{
	if (len <= buf->cap)
		return;
	buf->cap = Max(len, 1024);
	/* check-memory: allow single spill record/chunk buffer bounded by uint32 length */
	buf->p = buf->p ? repalloc_huge(buf->p, buf->cap) : MemoryContextAllocHuge(CurrentMemoryContext, buf->cap);
}

typedef struct Frame
{
	SpillSet   *set;
	uint32		next;
} Frame;

struct SiftGroupSpillIter
{
	SiftGroupSpill *sp;
	uint64		budget;
	bool		consume;
	SiftRecBuf	rec;
	SiftRecBuf	chunk;
	Frame		stack[SIFT_SPILL_MAX_DEPTH + 1];
	int			top;
	SiftSaltedHT ht;
	bool		live;
};

static inline uint64
iter_open_bytes(const SiftGroupSpillIter *it)
{
	return (uint64) it->sp->open_files * SPILL_FILE_BYTES;
}

/* Size recursive per-partition BufFiles to stay inside the replay memory budget alongside open parent sets. */
static uint32
split_partitions(const SiftGroupSpillIter *it, uint64 open)
{
	const uint64 room = it->budget > open ? it->budget - open : 0;
	const uint64 fit = room / 3 / SPILL_FILE_BYTES;

	return pg_prevpower2_32((uint32) Max(2, Min((uint64) 16, fit)));
}

static uint64
ht_peak_bytes(const SiftSaltedHT *ht)
{
	uint64		bytes = sift_ht_bytes(ht);

	if (ht->count + 64 > ht->grow_at)
		bytes += 2 * (uint64) ht->capacity * (sizeof(SiftAggSlot64) + 1);
	if (!ht->inline_ext && ht->count + 64 > ht->ext_cap)
		bytes += 2 * (uint64) ht->ext_cap * ht->ext_stride;
	return bytes;
}

static bool
over_budget(const SiftGroupSpillIter *it, const SiftRecMerge *m)
{
	const SiftRadixShape *sh = m->shape;
	const uint64 ht_bytes = ht_peak_bytes(m->ht) + m->dist_bytes + (sh->held != NULL ? sh->held(sh) : 0);
	const uint64 open = iter_open_bytes(it);
	const uint64 sub_bytes = (uint64) split_partitions(it, open) * SPILL_FILE_BYTES;
	const uint64 lim = it->budget > open + sub_bytes ? it->budget - open - sub_bytes : 0;

	return ht_bytes > Max(lim, (uint64) 32 * 1024);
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

/* Split an oversized bucket into a deeper SpillSet (budget-fitted sequential per-partition BufFiles) */
static SpillSet *
split_table(SiftGroupSpillIter *it, uint32 depth, uint32 nparts, uint64 records, uint64 *bytes)
{
	SpillSet   *sub = palloc(sizeof(SpillSet));
	PutArg		a = {sub, bytes, -1};

	set_init(sub, &it->sp->open_files, depth + 1, nparts, 0);
	sub->parent_records = records;
	it->sp->open[depth + 1] = sub;
	sift_rec_flush_ht(&it->ht, it->sp->shape, &it->rec, put_cb, &a);
	table_drop(it);
	return sub;
}

static int
sort_run_cmp(const uint8 *a, uint32 alen, uint64 ak0,
			 const uint8 *b, uint32 blen, uint64 bk0, void *arg)
{
	const SortRun *run = arg;

	(void) alen;
	(void) blen;
	if (ak0 != bk0)
		return ak0 < bk0 ? -1 : 1;
	if (!run->dist)
		return 0;
	{
		const SiftRecOrderKey ka = sift_rec_order_key(run->shape, a);
		const SiftRecOrderKey kb = sift_rec_order_key(run->shape, b);
		int			c;

		if (ka.nulls != kb.nulls)
			return ka.nulls < kb.nulls ? -1 : 1;
		c = Min(ka.klen, kb.klen) > 0 ? memcmp(ka.key, kb.key, Min(ka.klen, kb.klen)) : 0;
		if (c != 0)
			return c;
		if (ka.klen != kb.klen)
			return ka.klen < kb.klen ? -1 : 1;
		if (ka.kind != kb.kind)
			return ka.kind < kb.kind ? -1 : 1;
		c = Min(ka.vlen, kb.vlen) > 0 ? memcmp(ka.value, kb.value, Min(ka.vlen, kb.vlen)) : 0;
		if (c != 0)
			return c;
		return ka.vlen < kb.vlen ? -1 : (ka.vlen > kb.vlen ? 1 : 0);
	}
}

static void
sort_put(SortRun *run, uint64 hash, const uint8 *rec, uint32 len)
{
	sift_bsort_put_raw(run->sort, hash, rec, len);
}

static void
sort_put_cb(void *arg, uint64 hash, const uint8 *rec, uint32 len)
{
	sort_put(arg, hash, rec, len);
}

static void
sort_begin(SiftGroupSpillIter *it)
{
	SiftGroupSpill *sp = it->sp;
	SortRun    *run = palloc0(sizeof(SortRun));

	const uint64 open = iter_open_bytes(it);
	const uint64 sort_budget = it->budget > open ? Max(it->budget - open, (uint64) 32 * 1024) : (uint64) 32 * 1024;

	run->shape = sp->shape;
	run->dist = sp->shape->ext_dist_off != SIFT_HT_NO_EXT;
	run->sort = sift_bsort_begin_raw(sp->cxt, sort_budget, -1, false, true, sort_run_cmp, run);
	sp->run = run;
	sift_rec_flush_ht(&it->ht, sp->shape, &it->rec, sort_put_cb, run);
	table_drop(it);
}

static void
sort_end(SiftGroupSpill *sp)
{
	SortRun    *run = sp->run;

	sift_bsort_end(run->sort);
	pfree(run);
	sp->run = NULL;
}

static bool
sort_read(SortRun *run, SiftRecBuf *buf)
{
	const uint8 *rec;
	uint32		len;

	if (!sift_bsort_next_raw(run->sort, &rec, &len))
		return false;
	buf_fit(buf, len);
	memcpy(buf->p, rec, len);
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

static void
spill_table(SiftGroupSpillIter *it, uint32 depth, uint64 records, bool skew, SpillSet **sub, uint64 *bytes)
{
	const uint64 open = iter_open_bytes(it);
	const uint32 nparts = split_partitions(it, open);

	if (depth < SIFT_SPILL_MAX_DEPTH && !skew &&
		open + (uint64) nparts * SPILL_FILE_BYTES + 32 * 1024 <= it->budget)
		*sub = split_table(it, depth, nparts, records, bytes);
	else
		sort_begin(it);
}

static void
fold_rec(SiftGroupSpillIter *it, SiftRecMerge *m, uint32 depth, uint64 records, bool skew,
		 SpillSet **sub, uint64 *bytes, uint32 *n, uint64 *rec_bytes, const uint8 *rec, uint32 rlen)
{
	if (++(*n) % 64 == 0)
		CHECK_FOR_INTERRUPTS();
	if (it->sp->run)
		sort_put(it->sp->run, sift_rec_hash(rec), rec, rlen);
	else if (*sub)
		set_put(*sub, sift_rec_hash(rec), rec, rlen, bytes);
	else
	{
		sift_rec_merge(m, rec);
		*rec_bytes += rlen;
		if ((*n % 64 == 0 || *rec_bytes >= 16 * 1024) && (*rec_bytes = 0, over_budget(it, m)))
			spill_table(it, depth, records, skew, sub, bytes);
	}
}

static void
spill_seek_error(void)
{
	ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek a spill file of the groups"),
					errhint("Check the free space of the temporary tablespace.")));
}

/* Read partition `part` (sequential per-partition BufFile or chunk chain in set->file) */
static bool
iter_load(SiftGroupSpillIter *it, SpillSet *set, uint32 part)
{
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
	if (set->per_part)
	{
		BufFile    *pf = set->files[part];
		uint32		rlen;

		if (BufFileSeek(pf, 0, 0, SEEK_SET) != 0)
			spill_seek_error();
		while (BufFileReadMaybeEOF(pf, &rlen, sizeof(rlen), true) == sizeof(rlen))
		{
			buf_fit(&it->rec, rlen);
			memcpy(it->rec.p, &rlen, sizeof(rlen));
			if (rlen > sizeof(rlen))
				BufFileReadExact(pf, it->rec.p + sizeof(rlen), rlen - sizeof(rlen));
			fold_rec(it, &m, depth, records, skew, &sub, &bytes, &n, &rec_bytes, it->rec.p, rlen);
		}
	}
	else
	{
		BufFile    *f = set->file;
		BufFile    *index = NULL;
		SpillChunk	next = {.fn = set->tail_fn[part], .off = set->tail_off[part]};
		SpillChunk	page[64];
		const uint32 pages_per_block = BLCKSZ / sizeof(page);
		int64		pages = 0;
		uint32		used = 0;

		while (next.fn >= 0)
		{
			if (used == lengthof(page))
			{
				CHECK_FOR_INTERRUPTS();
				if (index == NULL)
					index = BufFileCreateTemp(false);
				BufFileWrite(index, page, sizeof(page));
				sift_phase_visit(sift_resource_id(agg_group_spill_replay, index_page_write_visits, count));
				pages++;
				used = 0;
			}
			if (BufFileSeek(f, next.fn, (off_t) next.off, SEEK_SET) != 0)
				spill_seek_error();
			page[used] = next;
			BufFileReadExact(f, &next, sizeof(next));
			page[used++].len = next.len;
		}
		for (;;)
		{
			while (used > 0)
			{
				const SpillChunk chunk = page[--used];
				uint32		pos = 0;

				if (BufFileSeek(f, chunk.fn, (off_t) chunk.off + sizeof(chunk), SEEK_SET) != 0)
					spill_seek_error();
				buf_fit(&it->chunk, chunk.len);
				BufFileReadExact(f, it->chunk.p, chunk.len);
				while (pos < chunk.len)
				{
					const uint8 *rec = it->chunk.p + pos;
					const uint32 rlen = sift_rec_len(rec);

					pos += rlen;
					fold_rec(it, &m, depth, records, skew, &sub, &bytes, &n, &rec_bytes, rec, rlen);
				}
			}
			if (pages == 0)
				break;
			pages--;
			if (BufFileSeekBlock(index, pages / pages_per_block) != 0 ||
				BufFileSeek(index, 0, (off_t) (pages % pages_per_block) * sizeof(page), SEEK_CUR) != 0)
				spill_seek_error();
			BufFileReadExact(index, page, sizeof(page));
			sift_phase_visit(sift_resource_id(agg_group_spill_replay, index_page_read_visits, count));
			used = lengthof(page);
		}
		if (index != NULL)
			BufFileClose(index);
	}
	if (!sub && !it->sp->run && over_budget(it, &m))
		spill_table(it, depth, records, skew, &sub, &bytes);
	if (m.ext_copy != NULL)
		pfree(m.ext_copy);
	if (!sub && !it->sp->run)
		return true;
	if (it->sp->run)
		sift_bsort_finish(it->sp->run->sort);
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
		while (p < set->nparts && (set->per_part ? set->files[p] == NULL : set->tail_fn[p] < 0))
			p++;
		if (p == set->nparts)
		{
			if (at > 0)
			{
				sp->open[set->depth] = NULL;
				set_free(set);
				pfree(set);
			}
			else if (it->consume && set->file != NULL)
			{
				BufFileClose(set->file);
				(*set->open_files)--;
				set->file = NULL;
			}
			it->top--;
			continue;
		}
		it->stack[at].next = p + 1;
		it->live = iter_load(it, set, p);
		if (it->consume || set->depth > 0)
		{
			if (set->per_part && set->files[p] != NULL)
			{
				BufFileClose(set->files[p]);
				(*set->open_files)--;
				set->files[p] = NULL;
			}
			else
				set->tail_fn[p] = -1;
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
	if (it->chunk.p)
		pfree(it->chunk.p);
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
