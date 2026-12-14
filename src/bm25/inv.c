/*
 * bm25/inv.c - the inverted buffer: docs and posting slices in memory, written as a segment or spilled to a sorted run (bm25/runs.h).
 */
#include "core/host.h"

#include "core/cmp.h"
#include "bm25/runs.h"
#include "bm25/runs_int.h"
#include "core/memtrack.h"

#define POOL_SHIFT		16
#define POOL_BLOCK		(1 << POOL_SHIFT)
#define POOL_MAX_BLOCKS	60000		/* pool blocks before spilling (single large doc on empty buffer may exceed) */
#define INV_MAX_BUDGET	((Size) 2 << 30)
#define POOL(b, a)		((b)->blocks[(a) >> POOL_SHIFT] + ((a) & (POOL_BLOCK - 1)))
#define NLEVELS			8
#define DOC_KEY(d)		((d) >> 16)
#define DOC_DL(d)		((uint16) (d))

static const uint16 slice_size[NLEVELS] = {16, 32, 64, 128, 256, 512, 1024, 2048};

/* A term's postings: varint(delta << 1 | tf > 1) [tf] [position record] over doc ordinals, in pool slices */
typedef struct InvTerm
{
	uint64		head;
	uint64		cur;
	uint64		end;			/* link field of the current slice */
	uint32		hash;
	uint32		term_off;
	uint32		df;
	uint32		last;			/* ordinal of the last doc */
	uint16		len;
	uint8		level;
	bool		haspos;			/* a position record follows each posting's tf */
} InvTerm;

struct SiftInvBuf
{
	MemoryContext parent;
	MemoryContext mcxt;			/* reset with the buffer */
	Size		budget;
	Size		fill;			/* bytes at which the buffer is full */
	Size		build_limit;
	uint64	   *docs;			/* key << 16 | dl, one cache line touch per posting */
	int			nf;				/* fields whose length each doc has (sift_inv_fields) */
	uint16		attr_layout;
	int64	   *attrs;
	uint8	   *nulls;
	uint16	   *fdl;			/* [doc][field] */
	uint32		ndocs;
	uint32		maxdocs;
	uint64		sum_dl;
	uint64		pos_bytes;
	InvTerm    *terms;
	uint32		nterms;
	uint32		maxterms;
	uint64	   *slots;			/* hash << 32 | term index + 1, 0 = free */
	uint32		mask;
	char	   *tbytes;
	Size		tlen;
	Size		tcap;
	uint8	  **blocks;
	uint64		nblocks;
	uint64		maxblocks;
	uint64		pool_next;
	bool		term_full;		/* a term has maxdf_full postings */
	uint32		maxdf_full;		/* the buffer is full when a term has this many postings */
	uint32		pool_room;		/* blocks of the pool the buffer leaves free for the doc it is about to take */
	Size		small_doc;		/* a doc of fewer bytes of text always fits those blocks */
	bool		positions;		/* docs carry position records */
	bool		f21;			/* Format 2.1 64-bit segment limits */
};

static uint32
pool_max(void)
{
	return TEST_KNOB(sift_test_pool_blocks, POOL_MAX_BLOCKS);
}

/* A leaf run holds a term up to half of a segment's limit, but at least this many postings (small test limits) */
#define MIN_RUN_POSTINGS	64

/* Bytes of the pool a doc takes for each byte of its text, at most (3 for a position, 1024 for a term of every 2 bytes) */
#define SMALL_DOC_BYTES	1100
typedef struct SliceReader
{
	uint64		cur;
	uint64		end;
	uint8		level;
} SliceReader;

/* Position records of a chunk of postings of one term, back to back */
typedef struct PosChunk
{
	uint8	   *buf;
	Size		len;
	Size		cap;
	uint32		plen[64];		/* CHUNK */
} PosChunk;

static void
inv_reserve(const SiftInvBuf *b, Size bytes)
{
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
	if (b->build_limit)
	{
		Size live = MemoryContextMemAllocated(b->parent, true);

		if (add_size(bytes, ALLOCSET_SMALL_MAXSIZE) > b->build_limit - Min(live, b->build_limit))
			ereport(ERROR,
					(errcode(ERRCODE_INSUFFICIENT_RESOURCES),
					 errmsg("maintenance_work_mem is too low for the sift build postings"),
					 errdetail("The participant holds %zu bytes and needs another %zu of its %zu bytes.", live, bytes, b->build_limit),
					 errhint("Raise maintenance_work_mem.")));
	}
#endif
}

static void
inv_init(SiftInvBuf *b)
{
	MemoryContext old = MemoryContextSwitchTo(b->mcxt);

	b->maxdocs = b->build_limit ? 256 : 1024;
	b->docs = palloc(b->maxdocs * sizeof(uint64));
	b->fdl = b->nf ? palloc(b->maxdocs * b->nf * sizeof(uint16)) : NULL;
	b->attrs = b->attr_layout ? palloc(b->maxdocs * SIFT_ATTR_COLS(b->attr_layout) * sizeof(int64)) : NULL;
	b->nulls = b->attr_layout ? palloc(b->maxdocs) : NULL;
	b->ndocs = 0;
	b->sum_dl = b->pos_bytes = 0;
	b->maxterms = b->build_limit ? 256 : 1024;
	b->terms = palloc(b->maxterms * sizeof(InvTerm));
	b->nterms = 0;
	b->mask = 2 * b->maxterms - 1;
	b->slots = palloc0((b->mask + 1) * sizeof(uint64));
	b->tcap = b->build_limit ? BLCKSZ : 2 * BLCKSZ;
	b->tbytes = palloc(b->tcap);
	b->tlen = 0;
	/* MEM[MEM-BM25-08]: SiftInvBuf blocks pointer array (60000*8 = 480KB eager even for 1-doc flush) */
	b->maxblocks = 64;
	b->blocks = palloc(b->maxblocks * sizeof(uint8 *));
	b->nblocks = 0;
	b->pool_next = 0;
	b->term_full = false;
	MemoryContextSwitchTo(old);
}

SiftInvBuf *
sift_inv_create(Size budget, MemoryContext mcxt, bool positions)
{
	SiftInvBuf *b = MemoryContextAllocZero(mcxt, sizeof(SiftInvBuf));

	b->positions = positions;
	b->parent = mcxt;
	b->budget = b->fill = Min(budget, INV_MAX_BUDGET);
	b->maxdf_full = Max(Min(Min(Max(sift_seg_postings(b->budget) / 2, MIN_RUN_POSTINGS),
								sift_blob_max(false) / (4 * BLOB_POSTING_BYTES)),
							PG_INT32_MAX), 1);
	b->pool_room = Max(pool_max() / 32, 3);
	b->small_doc = (Size) (b->pool_room - 2) * POOL_BLOCK / SMALL_DOC_BYTES;
	sift_inv_unpark(b);
	return b;
}

void
sift_inv_free(SiftInvBuf *b)
{
	MemoryContextDelete(b->mcxt);
	pfree(b);
}

void
sift_inv_f21(SiftInvBuf *b, bool f21)
{
	b->f21 = f21;
	b->maxdf_full = Max(Min(Min(Max(sift_seg_postings(b->budget) / 2, MIN_RUN_POSTINGS),
								sift_blob_max(f21) / (4 * BLOB_POSTING_BYTES)),
							PG_INT32_MAX), 1);
}

static void inv_reset(SiftInvBuf *b);

void
sift_inv_fields(SiftInvBuf *b, int nfields)
{
	SIFT_INVARIANT(b->ndocs == 0 && nfields >= 0 && nfields <= SIFT_MAX_FIELDS, "sift: field lengths of an inverted buffer set after its first doc");
	b->nf = nfields;
	inv_reset(b);
}

void
sift_inv_attrs(SiftInvBuf *b, uint16 layout)
{
	SIFT_INVARIANT(b->ndocs == 0, "sift: attributes set after the first doc");
	if (layout)
	{
		b->attr_layout = layout;
		inv_reset(b);
	}
}

static void
inv_reset(SiftInvBuf *b)
{
	MemoryContextReset(b->mcxt);
	inv_init(b);
}

/* Drops the buffer's blocks so a merge can use the slice, then builds the empty buffer again. */
void
sift_inv_park(SiftInvBuf *b)
{
	MemoryContextDelete(b->mcxt);
	b->mcxt = NULL;
}

void
sift_inv_set_build_limit(SiftInvBuf *b, Size bytes, Size fill)
{
	sift_inv_park(b);
	b->build_limit = bytes;
	b->fill = Min(fill, INV_MAX_BUDGET);
	sift_inv_unpark(b);
}

void
sift_inv_unpark(SiftInvBuf *b)
{
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
	if (b->build_limit)
		b->mcxt = AllocSetContextCreate(b->parent, "sift inverted buffer", ALLOCSET_SMALL_SIZES);
	else
#endif
		b->mcxt = sift_mem_allocset_create(b->parent, "sift inverted buffer");
	inv_init(b);
}

static Size
inv_doc_bytes(const SiftInvBuf *b)
{
	return sizeof(uint64) + b->nf * sizeof(uint16) +
		(b->attr_layout ? sizeof(uint8) + SIFT_ATTR_COLS(b->attr_layout) * sizeof(int64) : 0);
}

static Size
inv_mem(const SiftInvBuf *b)
{
	return (Size) b->maxdocs * inv_doc_bytes(b) + (Size) b->maxterms * sizeof(InvTerm) +
		(Size) (b->mask + 1) * sizeof(uint64) + b->tcap + (Size) b->nblocks * POOL_BLOCK;
}

static inline bool
inv_full(const SiftInvBuf *b)
{
	Size next_docs = b->build_limit && b->ndocs == b->maxdocs ? (Size) b->maxdocs * inv_doc_bytes(b) : 0;

	return inv_mem(b) + next_docs >= b->fill || b->nblocks + b->pool_room >= pool_max() ||
		b->ndocs >= TEST_KNOB(sift_test_run_docs, PG_INT32_MAX / 2) ||
		b->term_full || b->tlen + (Size) b->nterms * DICT_ENTRY_BYTES >= sift_dict_max(b->f21) / 4;
}

bool
sift_inv_full(const SiftInvBuf *b)
{
	return inv_full(b);
}

/*
 * Can the buffer take a doc of nterms terms and textlen bytes of text? Its terms must not exhaust the pool, which the doc
 * is not stopped by once added: a term takes a slice of 8 bytes, or one of up to 2 kB when its slice is full, and each
 * position at most 5 bytes of a record. A buffer that is not full always has room for a doc of fewer than small_doc bytes
 * (a token takes 2 bytes of text at least), so only larger ones need the check.
 */
bool
sift_inv_fits(const SiftInvBuf *b, int nterms, Size textlen)
{
	return (Size) b->nblocks * POOL_BLOCK + (Size) nterms * 2048 + 3 * textlen + 2 * POOL_BLOCK <= (Size) pool_max() * POOL_BLOCK;
}

Size
sift_inv_small_doc(const SiftInvBuf *b)
{
	return b->small_doc;
}

/* Is tid's key above that of the last doc? Docs must be added in ascending order */
bool
sift_inv_after(const SiftInvBuf *b, ItemPointer tid)
{
	return b->ndocs == 0 || sift_key_from_tid(tid) > DOC_KEY(b->docs[b->ndocs - 1]);
}

bool
sift_inv_empty(const SiftInvBuf *b)
{
	return b->ndocs == 0;
}

static uint64
pool_alloc(SiftInvBuf *b, uint32 size)
{
	uint64		a;

	if ((b->pool_next >> POOL_SHIFT) >= b->nblocks || (b->pool_next & (POOL_BLOCK - 1)) + size > POOL_BLOCK)
	{
		SIFT_INVARIANT(b->nblocks < pool_max() || b->ndocs <= 1, "sift: inverted buffer pool exhausted");
		if (b->nblocks == b->maxblocks)
		{
			b->maxblocks *= 2;
			inv_reserve(b, (Size) b->maxblocks * sizeof(uint8 *));
			/* check-memory: allow pool blocks spill at budget or immediately after a single large doc. */
			b->blocks = repalloc_huge(b->blocks, (Size) b->maxblocks * sizeof(uint8 *));
		}
		inv_reserve(b, POOL_BLOCK);
		b->blocks[b->nblocks++] = MemoryContextAlloc(b->mcxt, POOL_BLOCK);
		b->pool_next = (uint64) (b->nblocks - 1) << POOL_SHIFT;
	}
	a = b->pool_next;
	b->pool_next += size;
	return a;
}

static inline void
slice_put(SiftInvBuf *b, InvTerm *t, uint8 v)
{
	if (t->cur == t->end)
	{
		int			lvl = Min(t->level + 1, NLEVELS - 1);
		uint64		a = pool_alloc(b, slice_size[lvl]);

		memcpy(POOL(b, t->end), &a, sizeof(uint64));
		t->cur = a;
		t->end = a + slice_size[lvl] - sizeof(uint64);
		t->level = lvl;
	}
	*POOL(b, t->cur) = v;
	t->cur++;
}

static inline uint8
slice_get(const SiftInvBuf *b, SliceReader *r)
{
	uint8		v;

	if (r->cur == r->end)
	{
		r->level = Min(r->level + 1, NLEVELS - 1);
		memcpy(&r->cur, POOL(b, r->end), sizeof(uint64));
		r->end = r->cur + slice_size[r->level] - sizeof(uint64);
	}
	v = *POOL(b, r->cur);
	r->cur++;
	return v;
}

static inline void
chunk_put(PosChunk *pc, uint8 c)
{
	if (pc->len == pc->cap)
	{
		pc->cap = Max(4096, pc->cap * 2);
		SIFT_REGROW_HUGE_IN(CurrentMemoryContext, pc->buf, pc->cap);
	}
	pc->buf[pc->len++] = c;
}

/* Copies one varint of a slice stream and returns its value. */
static inline uint32
slice_varint(const SiftInvBuf *b, SliceReader *r, PosChunk *pc, RunIO *io)
{
	uint32		x = 0;

	for (int s = 0;; s += 7)
	{
		uint8		c = slice_get(b, r);

		if (io)
			io_put(io, &c, 1);
		else
			chunk_put(pc, c);
		x |= (uint32) (c & 0x7f) << s;
		if (!(c & 0x80))
			return x;
	}
}

static inline void
slice_record(const SiftInvBuf *b, SliceReader *r, PosChunk *pc, RunIO *io)
{
	if (slice_varint(b, r, pc, io) & 1)
	{
		uint32		n = slice_varint(b, r, pc, io);

		for (uint32 i = 0; i <= n; i++)
			slice_varint(b, r, pc, io);
	}
}

static void
grow_slots(SiftInvBuf *b)
{
	uint32		mask = b->mask * 2 + 1;
	Size bytes = (Size) (mask + 1) * sizeof(uint64);
	uint64 *slots;

	inv_reserve(b, bytes);
	slots = MemoryContextAllocExtended(b->mcxt, bytes, MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);

	for (uint32 i = 0; i <= b->mask; i++)
	{
		uint32		h = (b->slots[i] >> 32) & mask;

		if (b->slots[i] == 0)
			continue;
		while (slots[h])
			h = (h + 1) & mask;
		slots[h] = b->slots[i];
	}
	pfree(b->slots);
	b->slots = slots;
	b->mask = mask;
}

/* Term offsets are stored as uint32. */
static void
grow_term_bytes(SiftInvBuf *b, Size need)
{
	if (need > PG_UINT32_MAX)
		ereport(ERROR,
				(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
				 errmsg("sift: the distinct terms exceed the inverted buffer address range"),
				 errhint("Split the document into several rows.")));
	b->tcap = Min(b->tcap * 2, (Size) PG_UINT32_MAX);
	inv_reserve(b, b->tcap);
	/* check-memory: allow the arena is bounded by the uint32 term offsets. */
	b->tbytes = repalloc_huge(b->tbytes, b->tcap);
}

static InvTerm *
term_find(const SiftInvBuf *b, const SiftTermFreq *tf, uint32 *slot)
{
	uint32 h = tf->hash & b->mask;

	for (; b->slots[h]; h = (h + 1) & b->mask)
	{
		InvTerm *t = &b->terms[(uint32) b->slots[h] - 1];

		if (t->hash == tf->hash && t->len == tf->len && memcmp(b->tbytes + t->term_off, tf->term, tf->len) == 0)
			return t;
	}
	*slot = h;
	return NULL;
}

/* A term of the doc in ref: its index in the terms, or NEW_TERM and the free slot that ends its probe */
#define NEW_TERM ((uint32) 1 << 31)

/* Looks the doc's terms up, the slots first so their cache misses overlap; the number of new terms */
static uint32
resolve_terms(const SiftInvBuf *b, SiftTermFreq *terms, int nterms)
{
	uint32 fresh = 0;

	for (int i = 0; i < nterms; i++)
		__builtin_prefetch(&b->slots[terms[i].hash & b->mask]);
	for (int i = 0; i < nterms; i++)
	{
		uint32 slot = 0;
		InvTerm *t = term_find(b, &terms[i], &slot);

		terms[i].ref = t ? (uint32) (t - b->terms) : NEW_TERM | slot;
		fresh += t == NULL;
	}
	return fresh;
}

/* A new term from slot h on: another new term of the doc may have taken h */
static InvTerm *
term_new(SiftInvBuf *b, const SiftTermFreq *tf, uint32 h)
{
	InvTerm *t;

	if (b->nterms == b->maxterms)
	{
		uint32 cap = b->maxterms * 2;

		inv_reserve(b, (Size) cap * sizeof(InvTerm));
		/* check-memory: allow inv_full spills the terms at the inverted buffer budget. */
		b->terms = repalloc_huge(b->terms, (Size) cap * sizeof(InvTerm));
		b->maxterms = cap;
	}
	if (b->tlen + tf->len > b->tcap)
		grow_term_bytes(b, b->tlen + tf->len);
	t = &b->terms[b->nterms];
	memset(t, 0, sizeof(InvTerm));
	t->hash = tf->hash;
	t->len = tf->len;
	t->term_off = b->tlen;
	memcpy(b->tbytes + b->tlen, tf->term, tf->len);
	b->tlen += tf->len;
	t->head = t->cur = pool_alloc(b, slice_size[0]);
	t->end = t->head + slice_size[0] - sizeof(uint64);
	while (b->slots[h])
		h = (h + 1) & b->mask;
	b->slots[h] = (uint64) tf->hash << 32 | ++b->nterms;
	return t;
}

#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
Size
sift_inv_build_space(int fields, uint16 attrs)
{
	const Size slots = 256;
	Size docs = slots * (sizeof(uint64) + fields * sizeof(uint16) + SIFT_ATTR_COLS(attrs) * sizeof(int64) + 1);
	Size dict = slots * (sizeof(InvTerm) + 2 * sizeof(uint64)) + BLCKSZ;
	Size chunks = POOL_BLOCK + 5 * BLCKSZ;

	return docs + dict + chunks;
}

typedef struct InvPoolPlan
{
	uint64 block;
	uint32 used;
} InvPoolPlan;

static void
pool_plan(InvPoolPlan *pool, uint32 n)
{
	if (pool->used + n > POOL_BLOCK)
		pool->block++, pool->used = 0;
	pool->used += n;
}

static void
post_plan(const SiftInvBuf *b, InvPoolPlan *pool, const InvTerm *t, const SiftTermFreq *term)
{
	int level = t ? t->level : 0;
	uint32 room = t ? t->end - t->cur : slice_size[0] - sizeof(uint64);
	uint64 bits = (uint64) (b->ndocs - (t ? t->last : 0)) << 1;
	uint64 bytes = sift_varint_len(bits) + (term->tf > 1) + (b->positions ? term->poslen : 0);

	if (!t)
		pool_plan(pool, slice_size[0]);
	while (bytes > room)
	{
		bytes -= room;
		level = Min(level + 1, NLEVELS - 1);
		pool_plan(pool, slice_size[level]);
		room = slice_size[level] - sizeof(uint64);
	}
}

static Size
grow_plan(Size old, Size need, Size bytes)
{
	Size cost = 0;

	for (; old < need; old *= 2)
		cost += old * 2 * bytes + ALLOCSET_SMALL_MAXSIZE;
	return cost;
}

bool
sift_inv_admit(const SiftInvBuf *b, SiftTermFreq *terms, int nterms, Size available)
{
	InvPoolPlan pool = {.block = Max(b->nblocks, 1) - 1, .used = b->nblocks ?
		b->pool_next - ((b->nblocks - 1) << POOL_SHIFT) : 0};
	uint32 distinct = b->nterms + resolve_terms(b, terms, nterms);
	Size termbytes = b->tlen;
	Size cost = 0;

	for (int i = 0; i < nterms; i++)
	{
		bool fresh = terms[i].ref & NEW_TERM;

		termbytes += fresh ? terms[i].len : 0;
		post_plan(b, &pool, fresh ? NULL : &b->terms[terms[i].ref], &terms[i]);
	}
	if (pool.used && pool.block + 1 > b->nblocks)
	{
		uint64 blocks = pool.block + 1;

		if (b->ndocs && blocks > pool_max())
			return false;
		cost += (blocks - b->nblocks) * (POOL_BLOCK + ALLOCSET_SMALL_MAXSIZE);
		cost += grow_plan(b->maxblocks, blocks, sizeof(uint8 *));
	}
	if (b->ndocs == b->maxdocs)
		cost += b->maxdocs * 2 * inv_doc_bytes(b) + 4 * ALLOCSET_SMALL_MAXSIZE;
	cost += grow_plan(b->maxterms, distinct, sizeof(InvTerm));
	/* sift_inv_add_attrs grows the slots before the terms reach half of them */
	cost += grow_plan(b->mask + 1, (Size) distinct * 2 + 1, sizeof(uint64));
	cost += grow_plan(b->tcap, termbytes, sizeof(char));
	return cost <= available;
}

Size
sift_inv_spill_space(const SiftInvBuf *b)
{
	Size io = Min(IO_BUF, Max((Size) BLCKSZ, b->budget / 16));

	return 2 * io + (Size) b->nterms * 16 + 5 * BLCKSZ;
}

#endif

bool
sift_inv_add_attrs(SiftInvBuf *b, ItemPointer tid, SiftTermFreq *terms, int nterms, uint32 dl, const int64 *attrs, uint8 nulls)
{
	SiftKey		key = sift_key_from_tid(tid);
	uint32		ord = b->ndocs;
	int			nattrs = SIFT_ATTR_COLS(b->attr_layout);
	uint32		fresh = 0;

	SIFT_INVARIANT(!(ord > 0 && key <= DOC_KEY(b->docs[ord - 1])) && (nterms == 0) == (dl == 0),
				   "sift: inverted buffer docs must have ascending keys and dl > 0 iff terms");
	if (ord == b->maxdocs)
	{
		uint32		cap = b->maxdocs * 2;

		inv_reserve(b, (Size) cap * inv_doc_bytes(b));
		/* check-memory: allow inv_full accounts for the doc and field arrays in the buffer budget. */
		b->docs = repalloc_huge(b->docs, (Size) cap * sizeof(uint64));
		if (b->nf)
			b->fdl = repalloc_huge(b->fdl, (Size) cap * b->nf * sizeof(uint16)); /* check-memory: allow the same budget */
		if (nattrs)
		{
			/* check-memory: allow inv_full accounts for captured attributes in the buffer budget. */
			b->attrs = repalloc_huge(b->attrs, (Size) cap * nattrs * sizeof(int64));
			b->nulls = repalloc(b->nulls, cap);
		}
		b->maxdocs = cap;
	}
	if (nattrs)
	{
		memcpy(b->attrs + (Size) ord * nattrs, attrs, nattrs * sizeof(int64));
		b->nulls[ord] = nulls;
	}
	if (b->nf)
		sift_field_dl(terms, nterms, b->nf, b->fdl + (Size) ord * b->nf);
	dl = Min(dl, SIFT_MAX_DL);
	b->docs[ord] = key << 16 | dl;
	b->sum_dl += dl;
	b->ndocs++;
	for (int i = 0; i < nterms; i++)
		fresh += (terms[i].ref & NEW_TERM) != 0;
	if ((b->nterms + fresh) * 2 > b->mask)
	{
		while ((b->nterms + fresh) * 2 > b->mask)
			grow_slots(b);
		resolve_terms(b, terms, nterms);
	}
	/* the slots were looked up by sift_inv_admit; the terms then the slices, so their cache misses overlap */
	for (int i = 0; i < nterms; i++)
	{
		uint32		ref = terms[i].ref;
		InvTerm    *t = ref & NEW_TERM ? term_new(b, &terms[i], ref & ~NEW_TERM) : &b->terms[ref];

		terms[i].ref = t - b->terms;
		__builtin_prefetch(POOL(b, t->cur), 1);
	}
	for (int i = 0; i < nterms; i++)
	{
		InvTerm    *t = &b->terms[terms[i].ref];
		uint64		v = (uint64) (ord - t->last) << 1 | (terms[i].tf > 1);

		for (; v >= 0x80; v >>= 7)
			slice_put(b, t, (uint8) (v | 0x80));
		slice_put(b, t, (uint8) v);
		if (terms[i].tf > 1)
			slice_put(b, t, terms[i].tf);
		if (t->df == 0)
			t->haspos = b->positions && terms[i].pos != NULL;
		else
			SIFT_INVARIANT(t->haspos == (b->positions && terms[i].pos != NULL), "sift: the postings of a term must all have positions or none");
		if (t->haspos)
		{
			b->pos_bytes += terms[i].poslen;
			for (uint32 k = 0; k < terms[i].poslen; k++)
				slice_put(b, t, terms[i].pos[k]);
		}
		t->last = ord;
		t->df++;
		if (t->df >= b->maxdf_full)
			b->term_full = true;
	}
	return inv_full(b);
}

bool
sift_inv_add(SiftInvBuf *b, ItemPointer tid, SiftTermFreq *terms, int nterms, uint32 dl)
{
	resolve_terms(b, terms, nterms);
	return sift_inv_add_attrs(b, tid, terms, nterms, dl, NULL, 0);
}

/* Next posting of a term: doc ordinal and tf (see term_chunk) */
static inline void
term_next(const SiftInvBuf *b, SliceReader *r, uint32 *ord, uint8 *tf)
{
	uint64		v = 0;

	for (int s = 0;; s += 7)
	{
		uint8		c = slice_get(b, r);

		v |= (uint64) (c & 0x7f) << s;
		if (!(c & 0x80))
			break;
	}
	*ord += v >> 1;
	*tf = (v & 1) ? slice_get(b, r) : 1;
}

/* Postings of one term, decoded in chunks whose docs are prefetched */
typedef struct TermIter
{
	SliceReader r;
	uint32		ord;
	uint32		left;
	bool		haspos;
} TermIter;

#define CHUNK	64

static void
term_iter(const SiftInvBuf *b, const InvTerm *t, TermIter *it)
{
	it->r = (SliceReader) {t->head, t->head + slice_size[0] - sizeof(uint64), 0};
	it->ord = 0;
	it->left = t->df;
	it->haspos = t->haspos;
}

static int
term_chunk(const SiftInvBuf *b, TermIter *it, uint32 *ords, uint8 *tf, PosChunk *pc)
{
	int			n = Min(it->left, CHUNK);

	pc->len = 0;
	for (int i = 0; i < n; i++)
	{
		term_next(b, &it->r, &it->ord, &tf[i]);
		if (it->haspos)
		{
			Size start = pc->len;

			slice_record(b, &it->r, pc, NULL);
			pc->plen[i] = pc->len - start;
		}
		ords[i] = it->ord;
		__builtin_prefetch(&b->docs[it->ord]);
	}
	it->left -= n;
	return n;
}

typedef struct SortTerm
{
	uint64		prefix;
	uint32		idx;
} SortTerm;

static int
sort_term_cmp(const void *x, const void *y, void *arg)
{
	const SortTerm *a = x,
			   *c = y;
	const SiftInvBuf *b = arg;
	const InvTerm *ta = &b->terms[a->idx],
			   *tc = &b->terms[c->idx];

	if (a->prefix != c->prefix)
		return SIFT_CMP3(a->prefix, c->prefix);
	return sift_term_cmp(b->tbytes + ta->term_off, ta->len, b->tbytes + tc->term_off, tc->len);
}

/* Term indexes in byte order (allocated in the buffer's context) */
static SortTerm *
sorted_terms(SiftInvBuf *b)
{
	/* check-memory: allow bounded by b->nterms in the inverted buffer */
	SortTerm   *s = MemoryContextAllocHuge(b->mcxt, Max((Size) b->nterms, 1) * sizeof(SortTerm));

	for (uint32 i = 0; i < b->nterms; i++)
	{
		const char *p = b->tbytes + b->terms[i].term_off;
		uint64		pre = 0;

		for (int k = 0; k < 8; k++)
			pre = pre << 8 | (k < b->terms[i].len ? (uint8) p[k] : 0);
		s[i] = (SortTerm) {pre, i};
	}
	qsort_arg(s, b->nterms, sizeof(SortTerm), sort_term_cmp, b);
	return s;
}

/* Adds packed docs (key << 16 | dl) to a segment in batches */
static void
add_docs(SiftSegmentWriter *sw, const SiftInvBuf *b)
{
	SiftKey		keys[BATCH];
	uint16		dl[BATCH];

	for (uint32 i = 0; i < b->ndocs; i += BATCH)
	{
		int			k = Min(BATCH, b->ndocs - i);

		for (int j = 0; j < k; j++)
		{
			keys[j] = DOC_KEY(b->docs[i + j]);
			dl[j] = DOC_DL(b->docs[i + j]);
		}
		sift_segw_add_docs_attrs(sw, keys, dl, b->nf ? b->fdl + (Size) i * b->nf : NULL,
								b->attrs ? b->attrs + (Size) i * SIFT_ATTR_COLS(b->attr_layout) : NULL,
								b->nulls ? b->nulls + i : NULL, k);
	}
}

static uint16
posting_dl(const SiftInvBuf *b, const InvTerm *term, uint32 ord)
{
	unsigned char c = b->tbytes[term->term_off];

	return SIFT_FIELD_TERM(c, b->nf) ? b->fdl[(Size) ord * b->nf + c - SIFT_FIELD_BASE] : DOC_DL(b->docs[ord]);
}

bool
sift_inv_write_fits(const SiftInvBuf *b, Size available)
{
	/* Position records, their encoded blob and the position block's decoded gaps can coexist. */
	uint64 positions = b->pos_bytes * (sizeof(uint32) + 4);
	uint64 docs = (uint64) b->ndocs * (inv_doc_bytes(b) + sizeof(SiftKey) + 4);
	uint64 dict = (uint64) b->nterms * (sizeof(SortTerm) + DICT_ENTRY_BYTES) + b->tlen;

	return positions + docs + dict + 16 * BLCKSZ <= available;
}

void
sift_inv_write_tracked(SiftInvBuf *b, SiftWriteTarget *wt, uint64 gen, const SiftScoreRef *ref,
					   SiftSegEntry *entry, SiftWriteProgress progress, void *arg)
{
	MemoryContext cxt = sift_mem_allocset_create(b->parent, "sift segment write");
	MemoryContext old = MemoryContextSwitchTo(cxt);
	SiftSegmentWriter *sw = sift_segw_begin(wt, gen, ref, cxt, b->positions, b->budget);
	SiftAttrSrc *as = b->attr_layout ? NULL : sift_attr_src(wt, cxt);
	SortTerm   *order = sorted_terms(b);
	Batch	   *bt = palloc0(sizeof(Batch));
	PosChunk   *pc = palloc0(sizeof(PosChunk));

	bt->pos_limit = batch_pos_limit(b->budget);
	if (as)
		sift_segw_attrs(sw, as);
	else if (b->attr_layout)
		sift_segw_captured_attrs(sw, b->attr_layout);
	if (b->nf)
		sift_segw_fields(sw, b->nf);
	sift_segw_track(sw, progress, arg);
	add_docs(sw, b);
	for (uint32 i = 0; i < b->nterms; i++)
	{
		const InvTerm *t = &b->terms[order[i].idx];
		TermIter	it;
		uint32		ords[CHUNK];
		uint8		tf[CHUNK];

		bt->pw = sift_segw_begin_term(sw, b->tbytes + t->term_off, t->len);
		bt->n = 0;
		bt->haspos = t->haspos;
		term_iter(b, t, &it);
		for (int n; (n = term_chunk(b, &it, ords, tf, pc)) > 0;)
		{
			Size		off = 0;

			for (int k = 0; k < n; off += t->haspos ? pc->plen[k] : 0, k++)
				batch_put(bt, DOC_KEY(b->docs[ords[k]]), tf[k], posting_dl(b, t, ords[k]), pc->buf + off, pc->plen[k]);
		}
		batch_flush(bt);
		sift_segw_end_term(sw);
		if (i % 1024 == 0)
			CHECK_FOR_INTERRUPTS();
	}
	sift_segw_finish(sw, entry);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
	inv_reset(b);
}

void
sift_inv_write(SiftInvBuf *b, SiftWriteTarget *wt, uint64 gen, const SiftScoreRef *ref, SiftSegEntry *entry)
{
	sift_inv_write_tracked(b, wt, gen, ref, entry, NULL, NULL);
}

/*
 * Run file: varint ndocs, byte positions, (varint key delta, varint dl) per
 * doc; per term in byte order: varint len, bytes, varint df, byte (term has
 * position records), then per posting varint(key delta << 1 | tf > 1) [tf]
 * varint dl [position record]; varint 0 ends the run.
 */
static SiftRun *
spill_to(SiftInvBuf *b, SiftRun *run)
{
	MemoryContext old = MemoryContextSwitchTo(b->mcxt);
	RunIO		io;
	SortTerm   *order = sorted_terms(b);
	SiftKey		prev = 0;
	uint64		maxblob = 0,
				maxdf = 0;

	io_init_write(&io, run, b->budget);

	run->ndocs = b->ndocs;
	run->sum_dl = b->sum_dl;
	io_varint(&io, b->ndocs);
	io_varint(&io, b->positions);
	io_varint(&io, b->nf);
	io_varint(&io, b->attr_layout);
	for (uint32 i = 0; i < b->ndocs; prev = DOC_KEY(b->docs[i++]))
	{
		io_varint(&io, DOC_KEY(b->docs[i]) - prev);
		io_varint(&io, DOC_DL(b->docs[i]));
		for (int f = 0; f < b->nf; f++)
		{
			uint16		dl = b->fdl[(Size) i * b->nf + f];

			run->sum_fdl[f] += dl;
			io_varint(&io, dl);
		}
		if (b->attr_layout)
			io_put_attrs(&io, b->attr_layout, b->attrs + (Size) i * SIFT_ATTR_COLS(b->attr_layout), b->nulls[i]);
	}
	for (uint32 i = 0; i < b->nterms; i++)
	{
		const InvTerm *t = &b->terms[order[i].idx];
		TermIter	it;
		uint64		posbytes = 0;

		run_sample(&io, b->tbytes + t->term_off, t->len);
		io_varint(&io, t->len);
		io_put(&io, b->tbytes + t->term_off, t->len);
		io_varint(&io, t->df);
		io_varint(&io, t->haspos);
		prev = 0;
		term_iter(b, t, &it);
		for (uint32 k = 0; k < t->df; k++)
		{
			uint8 tf;

			term_next(b, &it.r, &it.ord, &tf);
			uint64 d = b->docs[it.ord];

			io_varint(&io, (DOC_KEY(d) - prev) << 1 | (tf > 1));
			if (tf > 1)
				io_put(&io, &tf, 1);
			io_varint(&io, posting_dl(b, t, it.ord));
			if (t->haspos)
			{
				uint64 at = io_tell(&io);

				slice_record(b, &it.r, NULL, &io);
				posbytes += io_tell(&io) - at;
			}
			prev = DOC_KEY(d);
		}
		maxdf = Max(maxdf, t->df);
		maxblob = Max(maxblob, t->df * BLOB_POSTING_BYTES + posbytes);
		if (i % 1024 == 0)
			CHECK_FOR_INTERRUPTS();
	}
	run_finish(run, &io);
	run->maxdf = maxdf;
	run->maxblob = maxblob;
	run->dict = b->tlen + (uint64) b->nterms * DICT_ENTRY_BYTES;
	MemoryContextSwitchTo(old);
	inv_reset(b);
	return run;
}

SiftRun *
sift_inv_spill(SiftInvBuf *b)
{
	return spill_to(b, run_new(b->parent, NULL, NULL, 0, 0, b->nf));
}

/* A run another process merges: the file sift-run-<worker>-<id> of the fileset, which the caller exports when done */
SiftRun *
sift_inv_spill_fileset(SiftInvBuf *b, RunHome *home)
{
	return spill_to(b, run_new_home(b->parent, home, b->nf));
}
