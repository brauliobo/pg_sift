/*
 * agg/par/radix.c - the two-phase radix-partitioned parallel aggregation of agg/par/radix.h.
 *
 * The records of a block are those of agg/ht/rec.h.
 */
#include "core/host.h"

#include "access/parallel.h"
#include "agg/par/radix.h"
#include "executor/instrument.h"
#include "fmgr.h"
#include "storage/proc.h"
#include "port/pg_bitutils.h"
#include "utils/wait_event.h"

static inline SiftRadixChunk *
chunk_at(SiftParCoord *c, uint32 idx)
{
	return (SiftRadixChunk *) ((char *) c + c->chunk_pool_off + (Size) idx * SIFT_RADIX_CHUNK_SIZE);
}

static inline SiftMorselQueue *
morsel_of(SiftParCoord *c)
{
	return (SiftMorselQueue *) ((char *) c + c->morsel_off);
}

static inline shm_mq *
queue_at(SiftParCoord *c, int w)
{
	return (shm_mq *) ((char *) c + c->mq_off + (Size) w * c->mq_size);
}

#define COORD_HDR	TYPEALIGN(SIFT_PAR_SHM_ALIGN, sizeof(SiftParCoord))
#define MORSEL_SPAN	TYPEALIGN(SIFT_PAR_SHM_ALIGN, sift_morsel_size(1))

static Size
mq_size_for(int n_workers)
{
	return n_workers >= SIFT_RADIX_MQ_WIDE_WORKERS ? SIFT_RADIX_MQ_WIDE_SIZE : SIFT_RADIX_MQ_SIZE;
}

Size
sift_par_coord_size(uint32 max_chunks, int n_workers)
{
	return sift_par_coord_size_custom(max_chunks) + mul_size(mq_size_for(n_workers), n_workers);
}

Size
sift_par_coord_size_custom(uint32 max_chunks)
{
	return SIFT_PAR_SHM_ALIGN + COORD_HDR + MORSEL_SPAN + mul_size(SIFT_RADIX_CHUNK_SIZE, max_chunks);
}

/* MEM[MEM-AGG-18]: parallel radix worker mq + stage (a worker's stage is n_parts * SIFT_RADIX_STAGE bytes besides its local table; the chunks of the pool stay within half of hash memory and the DSM cap) */
uint32
sift_par_budget_chunks(void)
{
	const uint64 budget = Min(get_hash_memory_limit() / 2, (uint64) SIFT_RADIX_DSM_POOL_MAX_BYTES);

	return (uint32) Max(1, budget / SIFT_RADIX_CHUNK_SIZE);
}

static void
coord_reset_parts(SiftParCoord *c)
{
	pg_atomic_write_u32(&c->next_part, 0);
	pg_atomic_write_u32(&c->next_free_chunk, 0);
	pg_atomic_write_u64(&c->total_rows_scanned, 0);
	pg_atomic_write_u64(&c->total_groups_out, 0);
	BarrierInit(&c->phase_barrier, 0);
	for (uint32 p = 0; p < c->n_parts; p++)
	{
		pg_atomic_write_u64(&c->parts[p].head, (uint64) SIFT_RADIX_NO_CHUNK << 32);
		pg_atomic_write_u64(&c->parts[p].est_rows, 0);
		pg_atomic_write_u32(&c->parts[p].spilled, 0);
	}
	for (uint32 w = 0; w < SIFT_RADIX_MAX_WORKERS; w++)
	{
		c->spill_dir[w].fn = -1;
		c->spill_dir[w].off = 0;
	}
}

static SiftParCoord *
coord_init(void *raw, dsm_segment *seg, uint32 n_parts, uint32 max_chunks, int n_workers, uint32 local_cap, Size mq_size)
{
	SiftParCoord *c = (SiftParCoord *) TYPEALIGN(SIFT_PAR_SHM_ALIGN, raw);
	const uint32 one_part_of_granules = 1;

	Assert(seg != NULL && n_workers >= 0);
	memset(c, 0, sizeof(*c));
	c->n_participants = n_workers + 1;
	c->n_parts = n_parts;
	c->stage_cap = (uint32) Max((uint64) SIFT_RADIX_STAGE_MIN,
								 Min((uint64) SIFT_RADIX_STAGE, get_hash_memory_limit() / c->n_participants / 4 / n_parts));
	c->radix_bits = __builtin_ctz(c->n_parts);
	c->max_chunks = max_chunks;
	c->local_cap = local_cap;
	c->mq_size = mq_size;
	c->morsel_off = COORD_HDR;
	c->chunk_pool_off = COORD_HDR + MORSEL_SPAN;
	c->mq_off = c->chunk_pool_off + (Size) SIFT_RADIX_CHUNK_SIZE * max_chunks;
	sift_morsel_init(morsel_of(c), 1, &one_part_of_granules, c->n_participants);
	pg_atomic_init_u32(&c->next_part, 0);
	pg_atomic_init_u32(&c->next_free_chunk, 0);
	pg_atomic_init_u64(&c->total_rows_scanned, 0);
	pg_atomic_init_u64(&c->total_groups_out, 0);
	for (uint32 p = 0; p < c->n_parts; p++)
	{
		SpinLockInit(&c->parts[p].rollover);
		pg_atomic_init_u64(&c->parts[p].head, 0);
		pg_atomic_init_u64(&c->parts[p].est_rows, 0);
		pg_atomic_init_u32(&c->parts[p].spilled, 0);
	}
	coord_reset_parts(c);
	SharedFileSetInit(&c->spill_files, seg);
	return c;
}

SiftParCoord *
sift_par_coord_init(void *raw, dsm_segment *seg, uint32 max_chunks, int n_workers, uint32 total_granules, uint32 local_cap)
{
	SiftParCoord *c = coord_init(raw, seg, sift_radix_parts(n_workers + 1), max_chunks, n_workers, local_cap, mq_size_for(n_workers));

	Assert(n_workers >= 1);
	sift_morsel_init(morsel_of(c), 1, &total_granules, c->n_participants);
	for (int w = 0; w < n_workers; w++)
		shm_mq_set_receiver(shm_mq_create(queue_at(c, w), c->mq_size), MyProc);
	return c;
}

SiftParCoord *
sift_par_coord_init_custom(void *raw, dsm_segment *seg, uint32 n_parts_radix, uint32 max_chunks, int n_workers, uint32 local_cap)
{
	Assert(n_parts_radix >= SIFT_MIN_RADIX_PARTS && n_parts_radix <= SIFT_MAX_RADIX_PARTS && (n_parts_radix & (n_parts_radix - 1)) == 0);
	return coord_init(raw, seg, n_parts_radix, max_chunks, n_workers, local_cap, 0);
}

void
sift_par_coord_reset(SiftParCoord *c)
{
	const uint32 one_part_of_granules = 1;

	SharedFileSetDeleteAll(&c->spill_files);
	c->rescan_gen++;
	coord_reset_parts(c);
	sift_morsel_init(morsel_of(c), 1, &one_part_of_granules, c->n_participants);
}

bool
sift_par_coord_spilled(SiftParCoord *c)
{
	return sift_par_coord_parts_spilled(c) > 0;
}

uint32
sift_par_coord_parts_spilled(SiftParCoord *c)
{
	uint32		n = 0;

	for (uint32 p = 0; p < c->n_parts; p++)
		n += pg_atomic_read_u32(&c->parts[p].spilled) != 0;
	return n;
}

void
sift_par_worker_attach_custom(SiftParCoord *c, dsm_segment *seg)
{
	SharedFileSetAttach(&c->spill_files, seg);
}

shm_mq_handle *
sift_par_worker_attach(SiftParCoord *c, dsm_segment *seg)
{
	shm_mq	   *mq;

	SIFT_INVARIANT(ParallelWorkerNumber >= 0 && (uint32) ParallelWorkerNumber + 1 < c->n_participants,
				   "parallel radix worker index fits the coordinator");
	mq = queue_at(c, ParallelWorkerNumber);
	SharedFileSetAttach(&c->spill_files, seg);
	shm_mq_set_sender(mq, MyProc);
	return shm_mq_attach(mq, seg, NULL);
}

shm_mq_handle **
sift_par_leader_queues(SiftParCoord *c, dsm_segment *seg, ParallelContext *pcxt)
{
	shm_mq_handle **h = palloc(sizeof(shm_mq_handle *) * Max(pcxt->nworkers_launched, 1));

	for (int w = 0; w < pcxt->nworkers_launched; w++)
		h[w] = shm_mq_attach(queue_at(c, w), seg, pcxt->worker[w].bgwhandle);
	return h;
}

static int
sift_par_participant(void)
{
	return ParallelWorkerNumber + 1;
}

bool
sift_par_next_morsel(SiftParCoord *c, uint32 *first, uint32 *n)
{
	SiftMorsel	m;

	if (!sift_morsel_claim(morsel_of(c), (uint32) sift_par_participant(), &m))
		return false;
	*first = m.first;
	*n = m.n;
	return true;
}

static uint32
barrier_event(void)
{
	static uint32 ev = 0;

	if (ev == 0)
		ev = WaitEventExtensionNew("SiftRadixBarrier");
	return ev;
}

int
sift_radix_join(SiftParCoord *c)
{
	return BarrierAttach(&c->phase_barrier);
}

void
sift_radix_scan_done(SiftParCoord *c)
{
	BarrierArriveAndWait(&c->phase_barrier, barrier_event());
}

void
sift_radix_leave(SiftParCoord *c)
{
	BarrierDetach(&c->phase_barrier);
}

bool
sift_par_next_part(SiftParCoord *c, uint32 *part)
{
	*part = pg_atomic_fetch_add_u32(&c->next_part, 1);
	return *part < c->n_parts;
}

/* ---- Phase 1: the local table and the writes into the partitions ---- */

typedef struct RadixSpillHdr
{
	int32		prev_fn;
	uint32		len;
	int64		prev_off;
} RadixSpillHdr;

struct SiftRadixLocal
{
	SiftParCoord *coord;
	const SiftRadixShape *shape;
	SiftSaltedHT ht;
	uint32		dist_elems;
	uint32		stage_cap;
	uint8	   *stage;			/* n_parts * stage_cap */
	uint32	   *stage_used;
	uint32	   *stage_items;
	uint64	   *part_items;		/* the records pushed to each partition: added to est_rows when the scan is done */
	uint32		pool_next;		/* the chunks of the pool this participant took and has not used: [pool_next, pool_end) */
	uint32		pool_end;
	BufFile    *spill_file;		/* SINGLE partitioned spill file for this participant (TemporaryDataOnDisk pattern) */
	int32		tail_fn[SIFT_MAX_RADIX_PARTS];
	off_t		tail_off[SIFT_MAX_RADIX_PARTS];
	SiftRecBuf	rec;			/* the record being built */
	bool		has_ht;			/* false: the caller keeps the groups (sift_radix_local_new_raw) */
};

static void
local_init_common(SiftRadixLocal *l, SiftParCoord *c)
{
	l->coord = c;
	l->stage_cap = c->stage_cap;
	l->stage = palloc(sizeof(uint8) * l->stage_cap * c->n_parts);
	l->stage_used = palloc0(sizeof(uint32) * c->n_parts);
	l->stage_items = palloc0(sizeof(uint32) * c->n_parts);
	l->part_items = palloc0(sizeof(uint64) * c->n_parts);
	for (uint32 p = 0; p < SIFT_MAX_RADIX_PARTS; p++)
		l->tail_fn[p] = -1;
}

SiftRadixLocal *
sift_radix_local_new(SiftParCoord *c, const SiftRadixShape *shape)
{
	SiftRadixLocal *l = palloc0(sizeof(SiftRadixLocal));

	l->shape = shape;
	l->has_ht = true;
	sift_rec_table_init(&l->ht, c->local_cap, shape);
	local_init_common(l, c);
	return l;
}

SiftRadixLocal *
sift_radix_local_new_raw(SiftParCoord *c)
{
	SiftRadixLocal *l = palloc0(sizeof(SiftRadixLocal));

	local_init_common(l, c);
	return l;
}

#define HEAD(chunk, used)	(((uint64) (chunk) << 32) | (used))
#define HEAD_CHUNK(t)		((uint32) ((t) >> 32))
#define HEAD_USED(t)		((uint32) (t))

/*
 * The next chunk of the pool: one of those the participant took with its last fetch-add, or a new batch of them when the pool is wide enough that the ones
 * it leaves unused are a small share of it. SIFT_RADIX_NO_CHUNK when the pool has none.
 */
static uint32
take_chunk(SiftRadixLocal *l)
{
	SiftParCoord *c = l->coord;
	uint32		batch;

	if (l->pool_next >= c->max_chunks)
		return SIFT_RADIX_NO_CHUNK;
	if (l->pool_next == l->pool_end)
	{
		batch = c->max_chunks >= (uint32) SIFT_RADIX_BATCH_POOL * c->n_participants ? SIFT_RADIX_CHUNK_BATCH : 1;
		l->pool_next = pg_atomic_fetch_add_u32(&c->next_free_chunk, batch);
		l->pool_end = l->pool_next + batch;
	}
	return l->pool_next < c->max_chunks ? l->pool_next++ : SIFT_RADIX_NO_CHUNK;
}

static bool
reserve(SiftRadixLocal *l, SiftRadixPart *part, uint32 len, uint32 *chunk, uint32 *at)
{
	SiftParCoord *c = l->coord;
	uint64		head = pg_atomic_read_u64(&part->head);

	for (;;)
	{
		const uint32 cur = HEAD_CHUNK(head);
		const uint32 used = HEAD_USED(head);

		if (cur != SIFT_RADIX_NO_CHUNK && used + len <= SIFT_RADIX_PAYLOAD)
		{
			if (!pg_atomic_compare_exchange_u64(&part->head, &head, HEAD(cur, used + len)))
				continue;
			*chunk = cur;
			*at = used;
		}
		else
		{
			uint32		idx;
			SiftRadixChunk *ch;

			/* A concurrent writer may have published a fresh head while
			 * this writer was waiting. Only its publisher takes a chunk. */
			SpinLockAcquire(&part->rollover);
			head = pg_atomic_read_u64(&part->head);
			if (HEAD_CHUNK(head) != cur)
			{
				SpinLockRelease(&part->rollover);
				continue;
			}
			idx = take_chunk(l);
			if (idx == SIFT_RADIX_NO_CHUNK)
			{
				SpinLockRelease(&part->rollover);
				return false;
			}
			ch = chunk_at(c, idx);
			pg_atomic_init_u32(&ch->committed, 0);
			ch->next_chunk = cur;
			(void) pg_atomic_exchange_u64(&part->head, HEAD(idx, len));
			SpinLockRelease(&part->rollover);
			*chunk = idx;
			*at = 0;
		}
		return true;
	}
}

static void
spill_name(char *name, Size size, const SiftParCoord *c, uint32 worker)
{
	snprintf(name, size, "g%u_w%u", c->rescan_gen, worker);
}

static void
spill_block(SiftRadixLocal *l, uint32 p, const void *block, uint32 len)
{
	SiftRadixPart *part = &l->coord->parts[p];
	RadixSpillHdr hdr;
	int			fn;
	off_t		off;

	if (l->spill_file == NULL)
	{
		char		name[48];
		int			w = sift_par_participant();

		SIFT_INVARIANT(w >= 0 && (uint32) w < l->coord->n_participants,
					   "parallel radix participant index fits the coordinator");
		spill_name(name, sizeof(name), l->coord, (uint32) w);
		l->spill_file = BufFileCreateFileSet(&l->coord->spill_files.fs, name);
	}
	BufFileTell(l->spill_file, &fn, &off);
	hdr.prev_fn = l->tail_fn[p];
	hdr.len = len;
	hdr.prev_off = (int64) l->tail_off[p];
	BufFileWrite(l->spill_file, &hdr, sizeof(hdr));
	BufFileWrite(l->spill_file, block, len);
	l->tail_fn[p] = fn;
	l->tail_off[p] = off;
	if (pg_atomic_read_u32(&part->spilled) == 0)
		pg_atomic_write_u32(&part->spilled, 1);
}

/* Appends a block of records to the chunks of the partition, or to the single spill file of the participant when no chunk is left or the block is more than a chunk holds */
static void
append_block(SiftRadixLocal *l, uint32 p, const void *block, uint32 len, uint32 n_items)
{
	SiftParCoord *c = l->coord;
	SiftRadixPart *part = &c->parts[p];
	SiftRadixChunk *ch;
	uint32		idx,
				at;

	l->part_items[p] += n_items;
	if (len > SIFT_RADIX_PAYLOAD || !reserve(l, part, len, &idx, &at))
	{
		spill_block(l, p, block, len);
		return;
	}
	ch = chunk_at(c, idx);
	memcpy((char *) (ch + 1) + at, block, len);
	pg_atomic_fetch_add_u32(&ch->committed, len);
}

static void
stage_flush(SiftRadixLocal *l, uint32 p)
{
	if (l->stage_used[p] == 0)
		return;
	append_block(l, p, l->stage + (size_t) p * l->stage_cap, l->stage_used[p], l->stage_items[p]);
	l->stage_used[p] = 0;
	l->stage_items[p] = 0;
}

/* The room for a record of at most stage_cap bytes at the end of the stage of the partition, which is flushed when it is full */
static uint8 *
stage_room(SiftRadixLocal *l, uint32 p, uint32 len)
{
	uint8	   *room;

	if (l->stage_used[p] + len > l->stage_cap)
		stage_flush(l, p);
	room = l->stage + (size_t) p * l->stage_cap + l->stage_used[p];
	l->stage_used[p] += len;
	l->stage_items[p]++;
	return room;
}

static void
put_record(SiftRadixLocal *l, uint32 p, const void *rec, uint32 len)
{
	if (len > l->stage_cap)
	{
		stage_flush(l, p);
		append_block(l, p, rec, len, 1);
		return;
	}
	memcpy(stage_room(l, p, len), rec, len);
}

void
sift_radix_put(SiftRadixLocal *l, uint64 hash, const void *rec, uint32 len)
{
	put_record(l, SIFT_HASH_RADIX(hash, l->coord->radix_bits), rec, len);
}

uint8 *
sift_radix_stage_slot(SiftRadixLocal *l, uint64 hash, uint32 len)
{
	return len > l->stage_cap ? NULL : stage_room(l, SIFT_HASH_RADIX(hash, l->coord->radix_bits), len);
}

static void
local_put(void *arg, uint64 hash, const uint8 *rec, uint32 len)
{
	SiftRadixLocal *l = arg;

	put_record(l, SIFT_HASH_RADIX(hash, l->coord->radix_bits), rec, len);
}

static void
local_flush(SiftRadixLocal *l)
{
	sift_rec_flush_ht(&l->ht, l->shape, &l->rec, local_put, l);
	sift_ht_clear(&l->ht);
	l->dist_elems = 0;
}

/* The table is emptied into the partitions before a group of key_len more bytes would take it past its slots, its distinct values, or its key bytes past those of its slots */
static inline void
local_make_room(SiftRadixLocal *l, uint32 key_len)
{
	if (l->ht.count >= l->ht.grow_at || l->dist_elems >= SIFT_PAR_LOCAL_DIST_MAX ||
		(l->ht.arena_used > 0 && (Size) l->ht.arena_used + key_len > (Size) l->coord->local_cap * sizeof(SiftAggSlot64)))
		local_flush(l);
}

static SiftAggSlot64 *
local_new_group(SiftRadixLocal *l, SiftAggSlot64 *s, bool found)
{
	if (!found && l->shape->init)
		l->shape->init(l->shape, s, l->ht.ext_stride ? sift_ht_ext(&l->ht, s) : NULL);
	return s;
}

SiftAggSlot64 *
sift_radix_local_upsert(SiftRadixLocal *l, uint64 hash, const SiftInlineKey16 *key, bool *found)
{
	SiftAggSlot64 *s;

	local_make_room(l, 0);
	s = sift_ht_upsert(&l->ht, hash, key, found);
	return local_new_group(l, s, *found);
}

SiftAggSlot64 *
sift_radix_local_upsert_wide(SiftRadixLocal *l, uint64 hash, const void *key, uint32 len, uint64 nulls, bool *found)
{
	SiftAggSlot64 *s;

	local_make_room(l, len);
	s = sift_ht_upsert_wide(&l->ht, hash, key, len, nulls, found);
	return local_new_group(l, s, *found);
}

uint8 *
sift_radix_local_ext(SiftRadixLocal *l, SiftAggSlot64 *slot)
{
	return sift_ht_ext(&l->ht, slot);
}

static SiftDistSet *
local_dist_set(SiftRadixLocal *l, SiftAggSlot64 *slot)
{
	SiftDistSet **set = (SiftDistSet **) (sift_ht_ext(&l->ht, slot) + l->shape->ext_dist_off);

	if (*set == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(l->ht.cxt);

		*set = sift_dist_new();
		MemoryContextSwitchTo(old);
	}
	return *set;
}

void
sift_radix_local_dist_add(SiftRadixLocal *l, SiftAggSlot64 *slot, uint64 v)
{
	l->dist_elems += sift_dist_add(local_dist_set(l, slot), v);
}

static void
radix_local_free(SiftRadixLocal *l)
{
	if (l->spill_file != NULL)
	{
		BufFileClose(l->spill_file);
		l->spill_file = NULL;
	}
	if (l->has_ht)
		sift_ht_destroy(&l->ht);
	pfree(l->stage);
	pfree(l->stage_used);
	pfree(l->stage_items);
	pfree(l->part_items);
	if (l->rec.p)
		pfree(l->rec.p);
	pfree(l);
}

void
sift_radix_local_finish(SiftRadixLocal *l)
{
	if (l->has_ht)
		local_flush(l);
	for (uint32 p = 0; p < l->coord->n_parts; p++)
	{
		stage_flush(l, p);
		if (l->part_items[p])
			pg_atomic_fetch_add_u64(&l->coord->parts[p].est_rows, l->part_items[p]);
	}
	if (l->spill_file != NULL)
	{
		SiftRadixSpillDir dir[SIFT_MAX_RADIX_PARTS];
		int			dir_fn;
		off_t		dir_off;
		uint32		w = (uint32) sift_par_participant();

		BufFileTell(l->spill_file, &dir_fn, &dir_off);
		for (uint32 p = 0; p < l->coord->n_parts; p++)
			dir[p] = (SiftRadixSpillDir) {.fn = l->tail_fn[p],.pad = 0,.off = (int64) l->tail_off[p]};
		BufFileWrite(l->spill_file, dir, l->coord->n_parts * sizeof(SiftRadixSpillDir));
		BufFileClose(l->spill_file);
		l->spill_file = NULL;
		SIFT_INVARIANT(w < SIFT_RADIX_MAX_WORKERS, "radix spill participant index must fit spill_dir");
		l->coord->spill_dir[w].off = (int64) dir_off;
		pg_write_barrier();
		l->coord->spill_dir[w].fn = dir_fn;
	}
	radix_local_free(l);
}

void
sift_radix_local_abort(SiftRadixLocal *l)
{
	radix_local_free(l);
}

/* ---- Phase 2: the merge of a partition ---- */

struct SiftRadixSpillReader
{
	MemoryContext cx;
	uint32		rescan_gen;
	uint32		n_parts;
	BufFile    *files[SIFT_RADIX_MAX_WORKERS];
	SiftRadixSpillDir *dirs[SIFT_RADIX_MAX_WORKERS];
	bool		tried[SIFT_RADIX_MAX_WORKERS];
	uint8	   *buf;
	uint32		cap;
};

static void
spill_reader_reset(SiftRadixSpillReader *sr)
{
	for (uint32 w = 0; w < SIFT_RADIX_MAX_WORKERS; w++)
	{
		if (sr->files[w] != NULL)
		{
			BufFileClose(sr->files[w]);
			sr->files[w] = NULL;
		}
		if (sr->dirs[w] != NULL)
		{
			pfree(sr->dirs[w]);
			sr->dirs[w] = NULL;
		}
		sr->tried[w] = false;
	}
}

SiftRadixSpillReader *
sift_radix_spill_reader_new(void)
{
	SiftRadixSpillReader *sr = palloc0(sizeof(SiftRadixSpillReader));

	sr->cx = CurrentMemoryContext;
	return sr;
}

void
sift_radix_spill_reader_free(SiftRadixSpillReader *sr)
{
	if (sr == NULL)
		return;
	spill_reader_reset(sr);
	if (sr->buf != NULL)
		pfree(sr->buf);
	pfree(sr);
}

static void
scan_spill_blocks(BufFile *f, SiftRadixSpillDir head, uint8 **bufp, uint32 *capp, MemoryContext cx, SiftRadixBlockFn fn, void *arg)
{
	while (head.fn >= 0)
	{
		RadixSpillHdr hdr;

		CHECK_FOR_INTERRUPTS();
		if (BufFileSeek(f, head.fn, (off_t) head.off, SEEK_SET) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek parallel spill block")));
		BufFileReadExact(f, &hdr, sizeof(hdr));
		if (hdr.len > *capp)
		{
			MemoryContext old = MemoryContextSwitchTo(cx);

			*capp = hdr.len;
			/* check-memory: allow single spill block read buffer bounded by uint32 block length */
			*bufp = *bufp != NULL ? repalloc_huge(*bufp, *capp) : MemoryContextAllocHuge(cx, *capp);
			MemoryContextSwitchTo(old);
		}
		BufFileReadExact(f, *bufp, hdr.len);
		fn(arg, *bufp, hdr.len);
		head.fn = hdr.prev_fn;
		head.off = hdr.prev_off;
	}
}

static void
scan_spill(SiftParCoord *c, SiftRadixSpillReader *sr, uint32 part, SiftRadixBlockFn fn, void *arg)
{
	SiftRadixSpillReader local = {0};
	const bool	pooled = sr != NULL;

	if (!pooled)
	{
		local.cx = CurrentMemoryContext;
		sr = &local;
	}
	else if (sr->rescan_gen != c->rescan_gen || sr->n_parts != c->n_parts)
	{
		spill_reader_reset(sr);
		sr->rescan_gen = c->rescan_gen;
		sr->n_parts = c->n_parts;
	}
	if (sr->buf == NULL)
	{
		sr->cap = SIFT_RADIX_PAYLOAD;
		sr->buf = MemoryContextAlloc(sr->cx, sr->cap);
	}
	pg_read_barrier();
	for (uint32 w = 0; w < c->n_participants && w < SIFT_RADIX_MAX_WORKERS; w++)
	{
		SiftRadixSpillDir head;

		if (c->spill_dir[w].fn < 0)
			continue;
		if (!sr->tried[w])
		{
			char		name[48];
			MemoryContext old = MemoryContextSwitchTo(sr->cx);
			BufFile    *f;

			sr->tried[w] = true;
			spill_name(name, sizeof(name), c, w);
			f = BufFileOpenFileSet(&c->spill_files.fs, name, O_RDONLY, true);
			if (f != NULL)
			{
				if (BufFileSeek(f, c->spill_dir[w].fn, (off_t) c->spill_dir[w].off, SEEK_SET) != 0)
					ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek parallel spill directory")));
				/* check-memory: allow spill directory bounded by n_parts * 16 bytes per worker */
				sr->dirs[w] = MemoryContextAlloc(sr->cx, (Size) c->n_parts * sizeof(SiftRadixSpillDir));
				BufFileReadExact(f, sr->dirs[w], (Size) c->n_parts * sizeof(SiftRadixSpillDir));
				sr->files[w] = f;
			}
			MemoryContextSwitchTo(old);
		}
		if (sr->files[w] == NULL)
			continue;
		head = sr->dirs[w][part];
		scan_spill_blocks(sr->files[w], head, &sr->buf, &sr->cap, sr->cx, fn, arg);
	}
	if (!pooled)
	{
		spill_reader_reset(sr);
		pfree(sr->buf);
	}
}

void
sift_radix_scan_part_with(SiftParCoord *c, SiftRadixSpillReader *sr, uint32 part, bool keep, SiftRadixBlockFn fn, void *arg)
{
	SiftRadixPart *pt = &c->parts[part];
	uint32		first = HEAD_CHUNK(pg_atomic_read_u64(&pt->head));

	for (uint32 i = first; i != SIFT_RADIX_NO_CHUNK;)
	{
		SiftRadixChunk *ch = chunk_at(c, i);

		CHECK_FOR_INTERRUPTS();
		fn(arg, (const uint8 *) (ch + 1), pg_atomic_read_u32(&ch->committed));
		i = ch->next_chunk;
	}
	if (pg_atomic_read_u32(&pt->spilled) != 0)
		scan_spill(c, sr, part, fn, arg);
}

void
sift_radix_scan_part(SiftParCoord *c, uint32 part, bool keep, SiftRadixBlockFn fn, void *arg)
{
	sift_radix_scan_part_with(c, NULL, part, keep, fn, arg);
}

/* ---- the output of a participant ---- */

#define SINK_BUF	(64 * 1024)

struct SiftRadixSink
{
	shm_mq_handle *mqh;
	SiftRadixConsume consume;
	void	   *arg;
	uint8		buf[SINK_BUF];
	uint32		used;
};

SiftRadixSink *
sift_radix_sink_new(shm_mq_handle *mqh, SiftRadixConsume consume, void *arg)
{
	SiftRadixSink *s = palloc0(sizeof(SiftRadixSink));

	s->mqh = mqh;
	s->consume = consume;
	s->arg = arg;
	return s;
}

static void
sink_send(SiftRadixSink *s, const void *data, Size len)
{
	if (shm_mq_send(s->mqh, len, data, false, true) == SHM_MQ_DETACHED)
		ereport(ERROR, (errcode(ERRCODE_CONNECTION_FAILURE), errmsg("lost connection to the parallel aggregate leader")));
}

static void
sink_flush(SiftRadixSink *s)
{
	if (s->used)
		sink_send(s, s->buf, s->used);
	s->used = 0;
}

void
sift_radix_sink_put(SiftRadixSink *s, const void *rec, uint32 len)
{
	const Size	padded = (Size) TYPEALIGN(8, (Size) len) + sizeof(uint32) * 2;

	if (s->mqh == NULL)
	{
		s->consume(s->arg, rec, len);
		return;
	}
	if ((Size) s->used + padded > SINK_BUF)
		sink_flush(s);
	if (padded > SINK_BUF)
	{
		/* check-memory: allow single record staging buffer for shm_mq_send */
		uint8	   *one = MemoryContextAllocExtended(CurrentMemoryContext, padded, MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);

		memcpy(one, &len, sizeof(len));
		memcpy(one + 8, rec, len);
		sink_send(s, one, padded);
		pfree(one);
		return;
	}
	memset(s->buf + s->used, 0, padded);
	memcpy(s->buf + s->used, &len, sizeof(len));
	memcpy(s->buf + s->used + 8, rec, len);
	s->used += (uint32) padded;
}

void
sift_radix_sink_finish(SiftRadixSink *s)
{
	if (s->mqh)
		sink_flush(s);
	pfree(s);
}

static uint32
drain_event(void)
{
	static uint32 ev = 0;

	if (ev == 0)
		ev = WaitEventExtensionNew("SiftRadixDrain");
	return ev;
}

/* The records of one message of a worker */
static void
consume_message(const void *data, Size nbytes, SiftRadixConsume consume, void *arg)
{
	for (Size off = 0; off < nbytes;)
	{
		uint32		len;

		memcpy(&len, (const char *) data + off, sizeof(len));
		consume(arg, (const char *) data + off + 8, len);
		off += TYPEALIGN(8, len) + 8;
	}
}

void
sift_radix_drain(shm_mq_handle **mqh, int n, SiftRadixConsume consume, void *arg)
{
	bool	   *done = palloc0(sizeof(bool) * Max(n, 1));
	int			left = n;

	while (left > 0)
	{
		bool		progressed = false;

		CHECK_FOR_INTERRUPTS();
		for (int w = 0; w < n; w++)
		{
			Size		nbytes;
			void	   *data;
			shm_mq_result r;

			if (done[w])
				continue;
			r = shm_mq_receive(mqh[w], &nbytes, &data, true);
			if (r == SHM_MQ_DETACHED)
			{
				done[w] = true;
				left--;
			}
			else if (r == SHM_MQ_SUCCESS)
			{
				consume_message(data, nbytes, consume, arg);
				progressed = true;
			}
		}
		if (left > 0 && !progressed)
		{
			(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_EXIT_ON_PM_DEATH, 0, drain_event());
			ResetLatch(MyLatch);
		}
	}
	pfree(done);
}
