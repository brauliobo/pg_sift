/*
 * agg/join/grace.c - the partitioned hash join (agg/join/grace.h).
 */
#include "agg/join/grace.h"
#include "agg/bytes.h"
#include "agg/gj_bits.h"
#include "agg/spill.h"

#define GJ_NO_PART		UINT32_MAX
#define GJ_MIN_BUDGET	(32 * 1024)
#define GJ_MAX_CHUNK	(64 * 1024)
#define GJ_MIN_CHUNK	1024
#define GJ_ROW_OVERHEAD	40

typedef struct GjRow
{
	uint64		hash;
	const uint8 *data;			/* key, then payload */
	uint32		next;			/* index + 1 of the next row of the bucket, 0: none */
	uint32		klen;
	uint32		plen;
	uint32		pad;
} GjRow;

typedef struct GjChunk
{
	struct GjChunk *next;
	uint32		size;
	uint32		used;
	uint8		data[];
} GjChunk;

typedef struct GjTab
{
	GjRow	   *rows;
	uint32		nrows;
	uint32		rcap;
	uint32	   *head;
	uint32		hcap;
	GjChunk    *chunks;
	uint64		arena_bytes;
	uint32		chunk_size;
} GjTab;

typedef struct GjRecHdr
{
	uint32		klen;
	uint32		plen;
} GjRecHdr;

typedef struct GjScan
{
	uint8	   *buf;
	uint32		cap;
} GjScan;

typedef enum GjStep
{
	GS_PARTS,					/* the next partition of the two sets */
	GS_PROBE,					/* its build file is in the table, the probe file is read */
	GS_BUILD_TAIL,				/* unmatched build rows of a loaded partition (RIGHT / FULL) */
	GS_BUILD_ONLY,				/* build rows of a partition whose probe file was empty (RIGHT / FULL) */
	GS_CHUNK_LOAD,				/* too much of one key: the next chunk of the build file into the table */
	GS_CHUNK_PROBE,				/* the probe file against the chunk */
	GS_CHUNK_BUILD_TAIL,		/* unmatched build rows of the current chunk (RIGHT / FULL) */
	GS_TAIL						/* the probe rows that matched no chunk */
} GjStep;

static inline bool
gj_preserves_probe(SiftJoinType t)
{
	return t == SGJ_LEFT || t == SGJ_FULL || t == SGJ_ANTI;
}

static inline bool
gj_preserves_build(SiftJoinType t)
{
	return t == SGJ_RIGHT || t == SGJ_FULL;
}

/* The partitions of a pair of sets being joined; a partition too big for the budget is split into a frame of the next level above this one */
typedef struct GjFrame
{
	uint32		level;
	SiftSpillSet *bset;
	SiftSpillSet *pset;
	uint32		nparts;
	uint32		next_part;
	uint32		part;
	GjStep		step;
	GjTab		t;
	GjScan		bsc;
	GjScan		psc;
	SiftGjBits *bits;
	uint64		ord;
	uint32		bord;			/* cursor over f->t.rows for unmatched build rows (RIGHT / FULL) */
	uint64		bhash;			/* the build record read that is not in a chunk yet */
	GjRecHdr	bh;
	const uint8 *bkey;
	const uint8 *bpay;
	bool		pending;
	bool		beof;
} GjFrame;

typedef struct GjCursor
{
	GjTab	   *tab;
	const uint8 *key;
	uint32		klen;
	uint64		hash;
	uint32		next;
	bool		unmatched;
	SiftGjBits *bits;
	uint64		ord;
	SiftJoinPair pair;
} GjCursor;

struct SiftGraceJoin
{
	MemoryContext cx;
	SiftJoinType type;
	uint64		budget;			/* the build side's: half of the hash memory */
	uint64		expect;
	uint32		level;
	GjCursor	cursor;
	GjTab		tab;
	SiftSpillSet *bset;
	SiftSpillSet *pset;
	SiftSpillSet *null_bset;	/* NULL-key build rows preserved by RIGHT / FULL */
	GjScan		null_sc;
	bool		null_tail_started;
	uint32		res_bord;		/* cursor over resident j->tab.rows for RIGHT / FULL */
	bool		res_tail_done;
	uint32		resident;
	bool		probing;
	bool		joining;		/* sift_gjoin_next began */
	SiftJoinMatchFn match_fn;
	void	   *match_ctx;
	GjFrame		frame[SIFT_GJOIN_MAX_LEVEL + 1];
	int			nframes;
	SiftBytes	rec;
	SiftGraceStats st;
};

static uint64
gj_tab_bytes(const GjTab *t)
{
	return (uint64) t->rcap * sizeof(GjRow) + (uint64) t->hcap * sizeof(uint32) + t->arena_bytes;
}

static void
gj_note_peak(SiftGraceJoin *j)
{
	j->st.peak_bytes = Max(j->st.peak_bytes, gj_tab_bytes(&j->tab));
}

static void
gj_tab_init(GjTab *t, uint64 budget)
{
	memset(t, 0, sizeof(*t));
	t->chunk_size = (uint32) Min(GJ_MAX_CHUNK, Max(GJ_MIN_CHUNK, budget / 8));
}

static void
gj_tab_free(GjTab *t)
{
	while (t->chunks != NULL)
	{
		GjChunk    *c = t->chunks;

		t->chunks = c->next;
		pfree(c);
	}
	if (t->rows != NULL)
		pfree(t->rows);
	if (t->head != NULL)
		pfree(t->head);
	t->rows = NULL;
	t->head = NULL;
	t->nrows = t->rcap = t->hcap = 0;
	t->arena_bytes = 0;
}

static uint64
gj_hash(uint32 level, const void *key, uint32 klen)
{
	uint64		h = hash_bytes_extended((const unsigned char *) key, (int) klen, level + 1000);

	h *= UINT64_C(0xD6E8FEB86659FD93);
	return h ^ (h >> 32);
}

static SiftGraceJoin *
gj_new(MemoryContext cx, SiftJoinType type, uint64 hash_mem, uint64 expect, uint32 level)
{
	SiftGraceJoin *j = MemoryContextAllocZero(cx, sizeof(SiftGraceJoin));

	j->cx = cx;
	j->type = type;
	j->budget = Max(hash_mem / 2, GJ_MIN_BUDGET);
	j->expect = expect;
	j->level = level;
	j->resident = GJ_NO_PART;
	gj_tab_init(&j->tab, j->budget);
	sift_bytes_init(&j->rec, cx);
	return j;
}

SiftGraceJoin *
sift_gjoin_create(MemoryContext cx, SiftJoinType type, uint64 hash_mem_bytes, uint64 est_build_bytes)
{
	return gj_new(cx, type, hash_mem_bytes, est_build_bytes, 0);
}

void
sift_gjoin_set_filter(SiftGraceJoin *j, SiftJoinMatchFn fn, void *ctx)
{
	j->match_fn = fn;
	j->match_ctx = ctx;
}

/* the bytes a row of klen + plen takes in a table, and the growth the table needs to hold it (including repalloc headroom) */
static uint64
gj_row_cost(const GjTab *t, uint32 klen, uint32 plen)
{
	uint64		c = (uint64) klen + plen + GJ_ROW_OVERHEAD;

	if (t->nrows + 1 > t->rcap)
	{
		const uint64 ncap = Max(t->rcap * 2, 64);

		c += ncap * sizeof(GjRow) + (uint64) pg_nextpower2_64(ncap) * sizeof(uint32);
	}
	return c;
}

static void
gj_tab_rehash(GjTab *t, MemoryContext cx, uint32 hcap)
{
	uint32	   *h;

	if (t->head != NULL)
	{
		pfree(t->head);
		t->head = NULL;
		t->hcap = 0;
	}
	/* check-memory: allow GjTab buckets are bounded by j->budget (half of the hash memory): past it rows spill to files */
	h = MemoryContextAllocHuge(cx, sizeof(uint32) * (Size) hcap);
	memset(h, 0, sizeof(uint32) * (Size) hcap);
	for (uint32 i = 0; i < t->nrows; i++)
	{
		uint32		b = (uint32) t->rows[i].hash & (hcap - 1);

		CHECK_FOR_INTERRUPTS();
		t->rows[i].next = h[b];
		h[b] = i + 1;
	}
	t->head = h;
	t->hcap = hcap;
}

static void
gj_tab_insert(GjTab *t, MemoryContext cx, uint64 hash, const void *key, uint32 klen, const void *payload, uint32 plen)
{
	const Size	len = (Size) klen + plen;
	GjChunk    *c = t->chunks;
	uint8	   *dst;
	GjRow	   *r;

	if (t->nrows == t->rcap)
	{
		uint32		ncap = Max(t->rcap * 2, 64);

		/* check-memory: allow the rows of the table are bounded by its budget (half of the hash memory): past it the rows spill to files */
		t->rows = t->rows ? repalloc_huge(t->rows, sizeof(GjRow) * (Size) ncap) : MemoryContextAllocHuge(cx, sizeof(GjRow) * (Size) ncap);
		t->rcap = ncap;
	}
	if (t->hcap < t->rcap)
		gj_tab_rehash(t, cx, t->rcap);
	if (c == NULL || c->size - c->used < len)
	{
		const Size	sz = Max(t->chunk_size, sizeof(GjChunk) + len);

		c = MemoryContextAlloc(cx, sz);
		c->size = (uint32) (sz - sizeof(GjChunk));
		c->used = 0;
		c->next = t->chunks;
		t->chunks = c;
		t->arena_bytes += sz;
	}
	dst = c->data + c->used;
	if (klen > 0)
		memcpy(dst, key, klen);
	if (plen > 0)
		memcpy(dst + klen, payload, plen);
	c->used += len;
	r = &t->rows[t->nrows];
	r->hash = hash;
	r->data = dst;
	r->klen = klen;
	r->plen = plen;
	r->pad = 0;
	r->next = t->head[(uint32) hash & (t->hcap - 1)];
	t->head[(uint32) hash & (t->hcap - 1)] = ++t->nrows;
}

/* a row is held, and spilled, as one allocation of its key and payload */
static void
gj_check_row(uint32 klen, uint32 plen)
{
	const uint64 need = (uint64) klen + plen + Max(sizeof(GjChunk), sizeof(GjRecHdr));

	if (need > MaxAllocSize)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a row of a hash join of %llu bytes is over 1 GB", (unsigned long long) need),
						errhint("Join on a shorter key or select fewer columns.")));
}

static void
gj_cursor_start(SiftGraceJoin *j, GjTab *t, uint64 hash, const void *key, uint32 klen,
				const uint8 *probe, uint32 plen, SiftGjBits *bits, uint64 ord)
{
	GjCursor   *c = &j->cursor;

	*c = (GjCursor) {.tab = t, .key = key, .klen = klen, .hash = hash, .bits = bits, .ord = ord,
		.unmatched = bits == NULL && gj_preserves_probe(j->type),
		.pair = {.probe = probe, .plen = plen}};
	if (t != NULL && t->hcap != 0 && !(j->type == SGJ_SEMI && bits != NULL && sift_gj_bits_get(bits, ord)))
		c->next = t->head[(uint32) hash & (t->hcap - 1)];
}

bool
sift_gjoin_probe_next(SiftGraceJoin *j, SiftJoinPair *pair)
{
	GjCursor   *c = &j->cursor;

	while (c->next != 0)
	{
		GjRow	   *r = &c->tab->rows[c->next - 1];
		SiftJoinPair cand;

		CHECK_FOR_INTERRUPTS();
		c->next = r->next;
		if (r->hash != c->hash || r->klen != c->klen || (c->klen > 0 && memcmp(r->data, c->key, c->klen) != 0))
			continue;
		cand = c->pair;
		cand.build = r->data + c->klen;
		cand.blen = r->plen;
		if (j->match_fn != NULL && !j->match_fn(j->match_ctx, &cand))
			continue;
		r->pad = 1;
		c->unmatched = false;
		if (c->bits != NULL)
		{
			sift_gj_bits_set(c->bits, c->ord);
			c->bits = NULL;
		}
		if (j->type == SGJ_SEMI || j->type == SGJ_ANTI)
			c->next = 0;
		if (j->type == SGJ_ANTI)
			return false;
		*pair = c->pair;
		if (j->type != SGJ_SEMI)
		{
			pair->build = cand.build;
			pair->blen = cand.blen;
		}
		return true;
	}
	if (!c->unmatched)
		return false;
	c->unmatched = false;
	*pair = c->pair;
	return true;
}

static void
gj_put_rec(SiftGraceJoin *j, SiftSpillSet *s, uint32 part, uint64 hash, const void *key, uint32 klen, const void *payload, uint32 plen)
{
	GjRecHdr	h = {klen, plen};

	sift_bytes_reset(&j->rec);
	sift_bytes_put(&j->rec, &h, sizeof(h));
	sift_bytes_put(&j->rec, key, klen);
	sift_bytes_put(&j->rec, payload, plen);
	sift_spill_put(s, part, hash, j->rec.buf, j->rec.len);
}

static uint32
gj_nparts(uint64 expect, uint64 budget)
{
	const uint32 n = sift_spill_nparts(expect, budget);
	const uint32 cap = (uint32) Max((uint64) SIFT_SPILL_MIN_PARTS, budget / (2 * 8192));

	return Min(n, cap);
}

/* The table is over its budget: the rows outside the resident partition go to their files; a second time (or under heavy skew) the resident partition goes too */
static void
gj_evict(SiftGraceJoin *j)
{
	GjTab		old = j->tab;
	uint32		nparts;
	uint32		keep;
	uint32		kept = 0;
	uint64		kept_bytes = 0;

	if (old.head != NULL)
	{
		pfree(old.head);
		old.head = NULL;
		old.hcap = 0;
	}
	if (j->bset == NULL)
	{
		nparts = gj_nparts(j->expect ? j->expect : gj_tab_bytes(&old) * 2, j->budget);
		j->bset = sift_spill_create(j->cx, nparts);
		j->resident = 0;
		j->st.partitions = nparts;
	}
	else
		j->resident = GJ_NO_PART;
	keep = j->resident;
	nparts = sift_spill_nparts_of(j->bset);
	j->st.max_level = Max(j->st.max_level, 1);
	gj_tab_init(&j->tab, j->budget);
	if (keep != GJ_NO_PART)
	{
		for (uint32 i = 0; i < old.nrows; i++)
		{
			const GjRow *r = &old.rows[i];

			if (sift_spill_part_of(r->hash, nparts) == keep)
			{
				kept++;
				kept_bytes += sizeof(GjRow) + sizeof(uint32) + r->klen + r->plen;
			}
		}
		if (kept == 0 || kept == old.nrows || kept_bytes > j->budget / 2)
		{
			keep = j->resident = GJ_NO_PART;
			kept = 0;
		}
		else
		{
			j->tab.rcap = Max(kept, 64);
			/* check-memory: allow pre-sized resident partition below budget/2, avoids repalloc spikes */
			j->tab.rows = MemoryContextAllocHuge(j->cx, sizeof(GjRow) * (Size) j->tab.rcap);
			gj_tab_rehash(&j->tab, j->cx, (uint32) pg_nextpower2_64(j->tab.rcap));
		}
	}
	for (uint32 i = 0; i < old.nrows; i++)
	{
		const GjRow *r = &old.rows[i];
		uint32		part = sift_spill_part_of(r->hash, nparts);

		CHECK_FOR_INTERRUPTS();
		if (part == keep)
			gj_tab_insert(&j->tab, j->cx, r->hash, r->data, r->klen, r->data + r->klen, r->plen);
		else
			gj_put_rec(j, j->bset, part, r->hash, r->data, r->klen, r->data + r->klen, r->plen);
	}
	gj_tab_free(&old);
	gj_note_peak(j);
}

void
sift_gjoin_build(SiftGraceJoin *j, const void *key, uint32 klen, bool key_null, const void *payload, uint32 plen)
{
	uint64		h;

	SIFT_INVARIANT(!j->probing, "hash join: build row after the probe began");
	if (key_null)
	{
		if (!gj_preserves_build(j->type))
			return;
		gj_check_row(0, plen);
		j->st.build_rows++;
		if (j->null_bset == NULL)
			j->null_bset = sift_spill_create(j->cx, 2);
		gj_put_rec(j, j->null_bset, 0, 0, NULL, 0, payload, plen);
		return;
	}
	gj_check_row(klen, plen);
	j->st.build_rows++;
	h = gj_hash(j->level, key, klen);
	for (;;)
	{
		if (j->bset != NULL)
		{
			uint32		part = sift_spill_part_of(h, sift_spill_nparts_of(j->bset));

			if (part != j->resident)
			{
				gj_put_rec(j, j->bset, part, h, key, klen, payload, plen);
				return;
			}
		}
		if (j->level < SIFT_GJOIN_MAX_LEVEL && j->tab.nrows > 0 && gj_tab_bytes(&j->tab) + gj_row_cost(&j->tab, klen, plen) > j->budget)
		{
			gj_evict(j);
			continue;
		}
		break;
	}
	gj_tab_insert(&j->tab, j->cx, h, key, klen, payload, plen);
	gj_note_peak(j);
}

void
sift_gjoin_build_done(SiftGraceJoin *j)
{
	j->probing = true;
	if (j->bset != NULL)
		j->pset = sift_spill_create(j->cx, sift_spill_nparts_of(j->bset));
}

void
sift_gjoin_probe(SiftGraceJoin *j, const void *key, uint32 klen, bool key_null, const void *payload, uint32 plen)
{
	uint64		h;

	SIFT_INVARIANT(j->probing, "hash join: probe row before the build side is done");
	j->st.probe_rows++;
	if (key_null)
	{
		gj_cursor_start(j, NULL, 0, NULL, 0, payload, plen, NULL, 0);
		return;
	}
	gj_check_row(klen, plen);
	h = gj_hash(j->level, key, klen);
	if (j->pset != NULL)
	{
		uint32		part = sift_spill_part_of(h, sift_spill_nparts_of(j->pset));

		if (part != j->resident)
		{
			gj_put_rec(j, j->pset, part, h, key, klen, payload, plen);
			return;
		}
	}
	gj_cursor_start(j, &j->tab, h, key, klen, payload, plen, NULL, 0);
}

/* ---- the partitions that went to files ---- */

static bool
gj_next(SiftSpillSet *s, uint32 part, GjScan *sc, uint64 *hash, const uint8 **key, GjRecHdr *h, const uint8 **payload)
{
	uint32		len;

	CHECK_FOR_INTERRUPTS();
	if (!sift_spill_get(s, part, hash, &sc->buf, &sc->cap, &len))
		return false;
	memcpy(h, sc->buf, sizeof(*h));
	*key = sc->buf + sizeof(*h);
	*payload = *key + h->klen;
	return true;
}

static void
gj_scan_free(GjScan *sc)
{
	if (sc->buf != NULL)
		pfree(sc->buf);
	*sc = (GjScan) {NULL, 0};
}

/* What the table of a build file takes once loaded (gj_load): a row for each record, a power of two of buckets, and its arena, which the file's bytes (headers too) bound */
static uint64
gj_est_bytes(const SiftSpillSet *s, uint32 part)
{
	const uint64 n = sift_spill_part_records(s, part);

	return sift_spill_part_bytes(s, part) + n * sizeof(GjRow) + pg_nextpower2_64(Max(n, 64)) * sizeof(uint32);
}

static GjFrame *
gj_top(SiftGraceJoin *j)
{
	return &j->frame[j->nframes - 1];
}

static void
gj_push(SiftGraceJoin *j, uint32 level, SiftSpillSet *bset, SiftSpillSet *pset)
{
	j->frame[j->nframes++] = (GjFrame) {.level = level,.bset = bset,.pset = pset,.nparts = sift_spill_nparts_of(bset),.step = GS_PARTS};
}

/* what a partition holds apart from its files */
static void
gj_frame_part_free(GjFrame *f)
{
	gj_tab_free(&f->t);
	gj_scan_free(&f->bsc);
	gj_scan_free(&f->psc);
	if (f->bits != NULL)
		sift_gj_bits_close(f->bits);
	f->bits = NULL;
}

/* the partition is joined: its files are closed */
static void
gj_part_done(GjFrame *f)
{
	gj_frame_part_free(f);
	sift_spill_drop(f->bset, f->part);
	sift_spill_drop(f->pset, f->part);
	f->step = GS_PARTS;
}

static void
gj_pop(SiftGraceJoin *j)
{
	GjFrame    *f = gj_top(j);

	gj_frame_part_free(f);
	sift_spill_free(f->bset);
	sift_spill_free(f->pset);
	if (f->level == 0)
		j->bset = j->pset = NULL;
	j->nframes--;
}

/* The two files are split again by the hash of the next level: the pairs of the halves are the partitions of a frame above this one */
static void
gj_resplit(SiftGraceJoin *j, GjFrame *f)
{
	const uint32 nsub = gj_nparts(gj_est_bytes(f->bset, f->part), j->budget);
	SiftSpillSet *bsub = sift_spill_create(j->cx, nsub);
	SiftSpillSet *psub = sift_spill_create(j->cx, nsub);
	uint64		hash;
	const uint8 *key, *payload;
	GjRecHdr	h;

	j->st.max_level = Max(j->st.max_level, f->level + 2);
	sift_spill_rewind(f->bset, f->part);
	while (gj_next(f->bset, f->part, &f->bsc, &hash, &key, &h, &payload))
	{
		const uint64 nh = gj_hash(f->level + 1, key, h.klen);

		gj_put_rec(j, bsub, sift_spill_part_of(nh, nsub), nh, key, h.klen, payload, h.plen);
	}
	sift_spill_drop(f->bset, f->part);
	sift_spill_rewind(f->pset, f->part);
	while (gj_next(f->pset, f->part, &f->psc, &hash, &key, &h, &payload))
	{
		const uint64 nh = gj_hash(f->level + 1, key, h.klen);

		gj_put_rec(j, psub, sift_spill_part_of(nh, nsub), nh, key, h.klen, payload, h.plen);
	}
	sift_spill_drop(f->pset, f->part);
	gj_scan_free(&f->bsc);
	gj_scan_free(&f->psc);
	j->st.spilled_bytes += sift_spill_total_bytes(bsub) + sift_spill_total_bytes(psub);
	gj_push(j, f->level + 1, bsub, psub);
}

/* The build file of the partition fits the budget: into the table, to be probed by the probe file */
static void
gj_load(SiftGraceJoin *j, GjFrame *f)
{
	const uint32 n = (uint32) sift_spill_part_records(f->bset, f->part);
	uint64		hash;
	const uint8 *key, *payload;
	GjRecHdr	h;

	gj_tab_init(&f->t, j->budget);
	/* check-memory: allow the build file fits j->budget (checked by gj_enter_part before gj_load) */
	f->t.rows = MemoryContextAllocHuge(j->cx, sizeof(GjRow) * (Size) Max(n, 1));
	f->t.rcap = Max(n, 1);
	gj_tab_rehash(&f->t, j->cx, (uint32) pg_nextpower2_64(Max(n, 64)));
	sift_spill_rewind(f->bset, f->part);
	while (gj_next(f->bset, f->part, &f->bsc, &hash, &key, &h, &payload))
		gj_tab_insert(&f->t, j->cx, hash, key, h.klen, payload, h.plen);
	sift_spill_drop(f->bset, f->part);
	j->st.peak_bytes = Max(j->st.peak_bytes, gj_tab_bytes(&f->t));
	sift_spill_rewind(f->pset, f->part);
	f->step = GS_PROBE;
}

/* A partition whose build side holds more than the budget in rows of one key: the build file in chunks, the probe file once for each, a bit for each probe row that has matched */
static void
gj_chunk_begin(SiftGraceJoin *j, GjFrame *f)
{
	sift_spill_rewind(f->bset, f->part);
	f->pending = f->beof = false;
	f->bits = (j->type == SGJ_INNER || j->type == SGJ_RIGHT) ? NULL : sift_gj_bits_open(j->cx);
	f->step = GS_CHUNK_LOAD;
}

static void
gj_chunk_load(SiftGraceJoin *j, GjFrame *f)
{
	gj_tab_init(&f->t, j->budget);
	for (;;)
	{
		if (!f->pending)
		{
			if (!gj_next(f->bset, f->part, &f->bsc, &f->bhash, &f->bkey, &f->bh, &f->bpay))
			{
				f->beof = true;
				break;
			}
			f->pending = true;
		}
		if (f->t.nrows > 0 && gj_tab_bytes(&f->t) + gj_row_cost(&f->t, f->bh.klen, f->bh.plen) > j->budget)
			break;
		gj_tab_insert(&f->t, j->cx, f->bhash, f->bkey, f->bh.klen, f->bpay, f->bh.plen);
		f->pending = false;
	}
	j->st.chunk_passes++;
	sift_spill_rewind(f->pset, f->part);
	f->ord = 0;
	f->step = GS_CHUNK_PROBE;
}

static void
gj_chunk_probed(SiftGraceJoin *j, GjFrame *f)
{
	j->st.peak_bytes = Max(j->st.peak_bytes, gj_tab_bytes(&f->t));
	gj_tab_free(&f->t);
	if (!f->beof || f->pending)
		f->step = GS_CHUNK_LOAD;
	else if (gj_preserves_probe(j->type))
	{
		sift_spill_rewind(f->pset, f->part);
		f->ord = 0;
		f->step = GS_TAIL;
	}
	else
		gj_part_done(f);
}

static void
gj_enter_part(SiftGraceJoin *j, GjFrame *f, uint32 part)
{
	f->part = part;
	if (sift_spill_part_records(f->pset, part) == 0)
	{
		if (gj_preserves_build(j->type) && sift_spill_part_records(f->bset, part) > 0)
		{
			sift_spill_rewind(f->bset, part);
			f->step = GS_BUILD_ONLY;
		}
		else
			sift_spill_drop(f->bset, part);
	}
	else if (gj_est_bytes(f->bset, part) <= j->budget)
		gj_load(j, f);
	else if (f->level < SIFT_GJOIN_MAX_LEVEL)
		gj_resplit(j, f);
	else
		gj_chunk_begin(j, f);
}

/* one probe row of the partition: its pairs are emitted */
static void
gj_probe_row(SiftGraceJoin *j, GjFrame *f)
{
	uint64		hash;
	const uint8 *key, *payload;
	GjRecHdr	h;

	if (!gj_next(f->pset, f->part, &f->psc, &hash, &key, &h, &payload))
	{
		if (gj_preserves_build(j->type))
		{
			f->bord = 0;
			f->step = GS_BUILD_TAIL;
		}
		else
			gj_part_done(f);
	}
	else
		gj_cursor_start(j, &f->t, hash, key, h.klen, payload, h.plen, NULL, 0);
}

static bool
gj_unmatched_build(const GjTab *t, uint32 *bord, SiftJoinPair *pair)
{
	while (*bord < t->nrows)
	{
		const GjRow *r = &t->rows[(*bord)++];

		if (r->pad == 0)
		{
			*pair = (SiftJoinPair) {.probe = NULL, .plen = 0, .build = r->data + r->klen, .blen = r->plen};
			return true;
		}
	}
	return false;
}

static void
gj_chunk_probe_row(SiftGraceJoin *j, GjFrame *f)
{
	uint64		hash;
	const uint8 *key, *payload;
	GjRecHdr	h;

	if (!gj_next(f->pset, f->part, &f->psc, &hash, &key, &h, &payload))
	{
		if (gj_preserves_build(j->type))
		{
			f->bord = 0;
			f->step = GS_CHUNK_BUILD_TAIL;
		}
		else
			gj_chunk_probed(j, f);
	}
	else
		gj_cursor_start(j, &f->t, hash, key, h.klen, payload, h.plen, f->bits, f->ord++);
}

static void
gj_tail_row(SiftGraceJoin *j, GjFrame *f)
{
	uint64		hash;
	const uint8 *key, *payload;
	GjRecHdr	h;

	if (!gj_next(f->pset, f->part, &f->psc, &hash, &key, &h, &payload))
		gj_part_done(f);
	else
	{
		if (!sift_gj_bits_get(f->bits, f->ord))
			gj_cursor_start(j, NULL, 0, NULL, 0, payload, h.plen, NULL, 0);
		f->ord++;
	}
}

/* what the join gives from one step of the partitions in files (and unmatched build rows for RIGHT / FULL): false when there is no more */
bool
sift_gjoin_next(SiftGraceJoin *j, SiftJoinPair *pair)
{
	SIFT_INVARIANT(j->probing, "hash join: finished before the build side was done");
	if (!j->joining)
	{
		j->joining = true;
		j->res_bord = 0;
		j->res_tail_done = !gj_preserves_build(j->type) || j->tab.nrows == 0;
		if (j->res_tail_done)
		{
			gj_tab_free(&j->tab);
			if (j->bset != NULL)
			{
				j->st.spilled_bytes = sift_spill_total_bytes(j->bset) + sift_spill_total_bytes(j->pset);
				gj_push(j, 0, j->bset, j->pset);
			}
		}
	}
	if (!j->res_tail_done)
	{
		if (gj_unmatched_build(&j->tab, &j->res_bord, pair))
			return true;
		j->res_tail_done = true;
		gj_tab_free(&j->tab);
		if (j->bset != NULL)
		{
			j->st.spilled_bytes = sift_spill_total_bytes(j->bset) + sift_spill_total_bytes(j->pset);
			gj_push(j, 0, j->bset, j->pset);
		}
	}
	while (j->nframes > 0)
	{
		GjFrame    *f = gj_top(j);

		if (sift_gjoin_probe_next(j, pair))
			return true;

		CHECK_FOR_INTERRUPTS();
		switch (f->step)
		{
			case GS_PARTS:
				if (f->next_part < f->nparts)
					gj_enter_part(j, f, f->next_part++);
				else
					gj_pop(j);
				break;
			case GS_PROBE:
				gj_probe_row(j, f);
				break;
			case GS_BUILD_TAIL:
				if (gj_unmatched_build(&f->t, &f->bord, pair))
					return true;
				gj_part_done(f);
				break;
			case GS_BUILD_ONLY:
				{
					uint64		hash;
					const uint8 *key, *payload;
					GjRecHdr	h;

					if (gj_next(f->bset, f->part, &f->bsc, &hash, &key, &h, &payload))
					{
						*pair = (SiftJoinPair) {.probe = NULL, .plen = 0, .build = payload, .blen = h.plen};
						return true;
					}
					gj_part_done(f);
				}
				break;
			case GS_CHUNK_LOAD:
				gj_chunk_load(j, f);
				break;
			case GS_CHUNK_PROBE:
				gj_chunk_probe_row(j, f);
				break;
			case GS_CHUNK_BUILD_TAIL:
				if (gj_unmatched_build(&f->t, &f->bord, pair))
					return true;
				gj_chunk_probed(j, f);
				break;
			case GS_TAIL:
				gj_tail_row(j, f);
				break;
		}
	}
	if (j->null_bset != NULL)
	{
		uint64		hash;
		const uint8 *key, *payload;
		GjRecHdr	h;

		if (!j->null_tail_started)
		{
			sift_spill_rewind(j->null_bset, 0);
			j->null_tail_started = true;
		}
		if (gj_next(j->null_bset, 0, &j->null_sc, &hash, &key, &h, &payload))
		{
			*pair = (SiftJoinPair) {.probe = NULL, .plen = 0, .build = payload, .blen = h.plen};
			return true;
		}
		gj_scan_free(&j->null_sc);
		sift_spill_free(j->null_bset);
		j->null_bset = NULL;
	}
	return false;
}

const SiftGraceStats *
sift_gjoin_stats(const SiftGraceJoin *j)
{
	return &j->st;
}

void
sift_gjoin_free(SiftGraceJoin *j)
{
	gj_tab_free(&j->tab);
	for (int i = 0; i < j->nframes; i++)
	{
		gj_frame_part_free(&j->frame[i]);
		if (j->frame[i].level > 0)
		{
			sift_spill_free(j->frame[i].bset);
			sift_spill_free(j->frame[i].pset);
		}
	}
	if (j->bset != NULL)
		sift_spill_free(j->bset);
	if (j->pset != NULL)
		sift_spill_free(j->pset);
	gj_scan_free(&j->null_sc);
	if (j->null_bset != NULL)
		sift_spill_free(j->null_bset);
	sift_bytes_free(&j->rec);
	pfree(j);
}
