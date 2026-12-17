#include "postgres.h"
#include "core/bounds.h"

#include "access/genam.h"
#include "access/table.h"
#include "miscadmin.h"
#include "storage/fd.h"
#include "utils/memutils.h"
#include "utils/wait_event.h"

#include "col/f2/cube/probe.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/probe.h"

#ifdef SIFT_TESTING
#include "executor/instrument.h"

static void
pair_work(const SiftScopePairMap *pm, const BufferUsage *start, uint64 wal, double rows)
{
	BufferUsage io = {0};

	BufferUsageAccumDiff(&io, &pgBufferUsage, start);
	elog(DEBUG1, "scope pair build: pid=%d probe=%d stats=%.0f members=%u keys=%u rows=" UINT64_FORMAT
		 " hit=" INT64_FORMAT " read=" INT64_FORMAT " dirty=" INT64_FORMAT " written=" INT64_FORMAT
		 " temp_read=" INT64_FORMAT " temp_written=" INT64_FORMAT " wal=" UINT64_FORMAT,
		 MyProcPid, pm->probe != NULL, rows, pm->nmembers, pm->nkeys, pm->npairs,
		 io.shared_blks_hit, io.shared_blks_read, io.shared_blks_dirtied, io.shared_blks_written,
		 io.temp_blks_read * BLCKSZ, io.temp_blks_written * BLCKSZ, pgWalUsage.wal_bytes - wal);
}
#endif

#define FANOUT 128
#define LEVELS 5
#define PAIR_COL_CACHE 8

StaticAssertDecl(sizeof(uint32) * 8 <= LEVELS * 7, "member directory must cover all ordinals");
StaticAssertDecl((PAIR_COL_CACHE & (PAIR_COL_CACHE - 1)) == 0, "pair page cache size must be power of two");

typedef SiftScopeMemberSpan Span;

typedef union PairBlock
{
	Span		spans[FANOUT];
	int64		keys[FANOUT];
	uint32		ords[sizeof(Span) * FANOUT / sizeof(uint32)];
} PairBlock;

typedef struct Column
{
	File		file;
	uint64		block;
	uint64		tag[PAIR_COL_CACHE];
	PairBlock	data[PAIR_COL_CACHE];
} Column;

typedef struct PairPages
{
	SiftScopePairProbe probe;
	SiftPairRef ref;
	bool		packed;
	const int64 *shared_keys;
	const int64 *shared_members;
	const uint64 *shared_offsets;
	const uint32 *shared_ords;
	MemoryContextCallback cleanup;
	Column		members;
	Column		keys;
	Column		ordinals;
	PairBlock	fences[LEVELS];
	uint64		last[LEVELS];
	uint64		base[LEVELS];
	uint32		count[LEVELS];
	int			top;
#ifdef SIFT_TESTING
	uint64		start_points;
	uint64		start_ords;
	uint64		start_requests;
	uint64		start_reads;
	uint64		ords;
	uint64		requests;
	uint64		reads;
	uint64		writes;
	uint32		max_pages;
#endif
} PairPages;

static void
write_block(PairPages *p, Column *c, const PairBlock *data)
{
	sift_phase_visit(sift_resource_id(scope_pair_probe, write_block_visits, count));
	CHECK_FOR_INTERRUPTS();
	if (FileWrite(c->file, (void *) data, sizeof(*data), c->block * sizeof(*data), WAIT_EVENT_BUFFILE_WRITE) != sizeof(*data))
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not write scope pair page: %m")));
	c->block++;
#ifdef SIFT_TESTING
	p->writes++;
#endif
}

static void
read_block(PairPages *p, Column *c, uint64 block, uint64 *last, PairBlock *data)
{
	sift_phase_visit(sift_resource_id(scope_pair_probe, read_block_visits, count));
#ifdef SIFT_TESTING
	if (!p->probe.quiet)
		p->requests++;
#endif
	if (*last == block)
		return;
	CHECK_FOR_INTERRUPTS();
	if (FileRead(c->file, data, sizeof(*data), block * sizeof(*data), WAIT_EVENT_BUFFILE_READ) != sizeof(*data))
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not read scope pair page: %m")));
	*last = block;
#ifdef SIFT_TESTING
	if (!p->probe.quiet)
		p->reads++;
#endif
}

static void
reset_col_cache(Column *c)
{
	memset(c->tag, 0xff, sizeof(c->tag));
}

static const PairBlock *
read_col_block(PairPages *p, Column *c, uint64 block)
{
	const uint32 slot = (uint32) (block & (PAIR_COL_CACHE - 1));

	read_block(p, c, block, &c->tag[slot], &c->data[slot]);
	return &c->data[slot];
}

static Span
member_at(void *arg, uint32 pos)
{
	PairPages  *p = arg;
	Column	   *c = &p->members;

	sift_phase_visit(sift_resource_id(scope_pair_probe, member_at_visits, count));
	if (p->packed)
		return (Span) {p->shared_members[pos], p->shared_offsets[pos], p->shared_offsets[pos + 1]};
	return read_col_block(p, c, pos / FANOUT)->spans[pos % FANOUT];
}

static int64
key_at(void *arg, uint32 pos)
{
	PairPages  *p = arg;
	Column	   *c = &p->keys;

	sift_phase_visit(sift_resource_id(scope_pair_probe, key_at_visits, count));
	if (p->packed)
		return p->shared_keys[pos];
	return read_col_block(p, c, pos / FANOUT)->keys[pos % FANOUT];
}

static uint32
ordinal_at(void *arg, uint64 pos)
{
	PairPages  *p = arg;
	Column	   *c = &p->ordinals;

	sift_phase_visit(sift_resource_id(scope_pair_probe, ordinal_at_visits, count));
#ifdef SIFT_TESTING
	if (!p->probe.quiet)
		p->ords++;
#endif
	if (p->packed)
		return p->shared_ords[pos];
	return read_col_block(p, c, pos / lengthof(c->data[0].ords))->ords[pos % lengthof(c->data[0].ords)];
}

/* Each level holds one upper fence per child page. The leaf position is also the member ordinal. */
static uint32
lower_bound(void *arg, int64 member)
{
	PairPages  *p = arg;
	uint32		first = 0;

#ifdef SIFT_TESTING
	const uint64 start = p->requests;
#endif
	sift_phase_visit(sift_resource_id(scope_pair_probe, lower_bound_visits, count));
	for (int level = p->top; level >= 0; level--)
	{
		const PairBlock *page;
		uint32		lo = 0, hi = Min(FANOUT, p->count[level] - first);

		if (level > 0)
		{
			read_block(p, &p->members, p->base[level] + first / FANOUT, &p->last[level], &p->fences[level]);
			page = &p->fences[level];
		}
		else
			page = read_col_block(p, &p->members, p->base[0] + first / FANOUT);
#ifdef SIFT_TESTING
		if (!p->probe.quiet)
			p->max_pages = Max(p->max_pages, p->requests - start);
#endif
		while (lo < hi)
		{
			uint32		mid = (lo + hi) / 2;

			if (page->spans[mid].id < member)
				lo = mid + 1;
			else
				hi = mid;
		}
		first += lo;
		if (first == p->count[level])
			return p->ref.nmembers;
		if (level > 0)
			first *= FANOUT;
	}
	return first;
}

static void
index_layout(PairPages *p)
{
	p->count[0] = p->ref.nmembers;
	sift_phase_visit(sift_resource_id(scope_pair_probe, index_layout_visits, count));
	while (p->count[p->top] > FANOUT)
	{
		int			l = ++p->top;

		p->count[l] = (p->count[l - 1] - 1) / FANOUT + 1;
		p->base[l] = p->base[l - 1] + p->count[l];
		p->last[l] = UINT64_MAX;
	}
}

static void
finish_pages(PairPages *p)
{
	Column	   *m = &p->members;

	sift_phase_visit(sift_resource_id(scope_pair_probe, finish_pages_visits, count));
	if (p->ref.nmembers % FANOUT)
		write_block(p, m, &m->data[0]);
	if (p->ref.npairs % lengthof(p->ordinals.data[0].ords))
		write_block(p, &p->ordinals, &p->ordinals.data[0]);
	index_layout(p);
	for (int level = 1; level <= p->top; level++)
	{
		PairBlock  *out = &p->fences[level];
		uint64		last = UINT64_MAX;

		for (uint32 i = 0; i < p->count[level]; i++)
		{
			uint32		n = Min(FANOUT, p->count[level - 1] - i * FANOUT);

			read_block(p, m, p->base[level - 1] + i, &last, &m->data[0]);
			out->spans[i % FANOUT].id = m->data[0].spans[n - 1].id;
			if ((i + 1) % FANOUT == 0 || i + 1 == p->count[level])
				write_block(p, m, out);
		}
	}
	m->block = p->ordinals.block = UINT64_MAX;
	reset_col_cache(m);
	reset_col_cache(&p->ordinals);
}

static void
append_member(PairPages *p, Span span)
{
	Column	   *m = &p->members;

	if (span.end - span.first == 1)
		p->ref.nsingle++;
	else if (!p->ref.has_multi)
	{
		p->ref.has_multi = true;
		p->ref.first_multi = span.id;
	}
	m->data[0].spans[p->ref.nmembers % FANOUT] = span;
	p->ref.nmembers++;
	if (p->ref.nmembers % FANOUT == 0)
		write_block(p, m, &m->data[0]);
}

static void
append_ord(PairPages *p, uint32 ord)
{
	Column	   *c = &p->ordinals;

	c->data[0].ords[p->ref.npairs % lengthof(c->data[0].ords)] = ord;
	p->ref.npairs++;
	if (p->ref.npairs % lengthof(c->data[0].ords) == 0)
		write_block(p, c, &c->data[0]);
}

static void
append_key(PairPages *p, int64 key)
{
	p->keys.data[0].keys[p->ref.nkeys % FANOUT] = key;
	p->ref.nkeys++;
	if (p->ref.nkeys % FANOUT == 0)
		write_block(p, &p->keys, &p->keys.data[0]);
}

static void
finish_keys(PairPages *p)
{
	if (p->ref.nkeys % FANOUT)
		write_block(p, &p->keys, &p->keys.data[0]);
	p->keys.block = UINT64_MAX;
	reset_col_cache(&p->keys);
}

#ifdef SIFT_TESTING
void
sift_f2s_pair_fold(const SiftScopePairMap *pm, bool begin)
{
	if (pm->probe == NULL)
		return;
	PairPages  *p = pm->probe->arg;

	if (begin)
	{
		p->start_points = p->probe.lookups;
		p->start_ords = p->ords;
		p->start_requests = p->requests;
		p->start_reads = p->reads;
		p->max_pages = 0;
	}
	else
		elog(DEBUG1, "scope pair fold: pid=%d lookups=" UINT64_FORMAT " ordinals=" UINT64_FORMAT
			 " requests=" UINT64_FORMAT " reads=" UINT64_FORMAT " max_pages=%u bytes=%zu",
			 MyProcPid, p->probe.lookups - p->start_points, p->ords - p->start_ords,
			 p->requests - p->start_requests, p->reads - p->start_reads, p->max_pages,
			 MemoryContextMemAllocated(GetMemoryChunkContext(p), true) + sizeof(*pm));
}
#endif

static void
close_pages(void *arg)
{
	PairPages  *p = arg;

	sift_phase_visit(sift_resource_id(scope_pair_probe, close_pages_visits, count));
#ifdef SIFT_TESTING
	elog(DEBUG1, "scope pair view: pid=%d lookups=" UINT64_FORMAT " ordinals=" UINT64_FORMAT
		 " requests=" UINT64_FORMAT " reads=" UINT64_FORMAT " writes=" UINT64_FORMAT " max_pages=%u",
		 MyProcPid, p->probe.lookups, p->ords, p->requests, p->reads, p->writes, p->max_pages);
#endif
	if (!p->packed)
	{
		FileClose(p->members.file);
		FileClose(p->keys.file);
		FileClose(p->ordinals.file);
	}
	MemoryContextDelete(GetMemoryChunkContext(p));
}

static SiftScopePairMap
view(PairPages *p)
{
	SiftPairRef *r = &p->ref;

	sift_phase_visit(sift_resource_id(scope_pair_probe, view_visits, count));
	p->probe = (SiftScopePairProbe) {.arg = p,.lower_bound = p->packed ? NULL : lower_bound,.member_at = member_at,
		.key_at = key_at,.ordinal_at = ordinal_at,.close = close_pages,.nsingle = r->nsingle,
		.repeat = r->repeat,.has_multi = r->has_multi,.first_multi = r->first_multi};
	return (SiftScopePairMap) {.probe = &p->probe,.nmembers = r->nmembers,.nkeys = r->nkeys,
		.npairs = r->npairs,.from_btree = r->from_btree};
}

static void
drop_files(void *arg)
{
	sift_phase_visit(sift_resource_id(scope_pair_probe, drop_files_visits, count));
	HOLD_INTERRUPTS();
	FileSetDeleteAll(arg);
	RESUME_INTERRUPTS();
}

static PairPages *
new_pages(void)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "scope pair pages");
	PairPages  *p = MemoryContextAllocZero(cx, sizeof(*p));

	sift_phase_visit(sift_resource_id(scope_pair_probe, new_pages_visits, count));
	FileSetInit(&p->ref.files);
	p->cleanup = (MemoryContextCallback) {.func = drop_files,.arg = &p->ref.files};
	MemoryContextRegisterResetCallback(cx, &p->cleanup);
	p->members.file = FileSetCreate(&p->ref.files, "members");
	p->keys.file = FileSetCreate(&p->ref.files, "keys");
	p->ordinals.file = FileSetCreate(&p->ref.files, "ordinals");
	return p;
}

static void
attach_packed(PairPages *p, const void *page)
{
	p->packed = true;
	p->shared_keys = (const int64 *) page;
	p->shared_members = p->shared_keys + p->ref.nkeys;
	p->shared_offsets = (const uint64 *) (p->shared_members + p->ref.nmembers);
	p->shared_ords = (const uint32 *) (p->shared_offsets + p->ref.nmembers + 1);
}

SiftScopePairMap
sift_f2s_pair_attach(const SiftPairRef *ref, const void *page)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "scope pair reader");
	PairPages  *p = MemoryContextAllocZero(cx, sizeof(*p));

	sift_phase_visit(sift_resource_id(scope_pair_probe, f2s_pair_attach_visits, count));
	p->ref = *ref;
	if (ref->packed)
	{
		attach_packed(p, page);
		return view(p);
	}
	p->members.file = FileSetOpen(&p->ref.files, "members", O_RDONLY);
	p->keys.file = FileSetOpen(&p->ref.files, "keys", O_RDONLY);
	p->ordinals.file = FileSetOpen(&p->ref.files, "ordinals", O_RDONLY);
	if (p->members.file < 0 || p->keys.file < 0 || p->ordinals.file < 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not open scope pair pages: %m")));
	p->members.block = p->keys.block = p->ordinals.block = UINT64_MAX;
	reset_col_cache(&p->members);
	reset_col_cache(&p->keys);
	reset_col_cache(&p->ordinals);
	index_layout(p);
	return view(p);
}

/* A resident pair map is shared verbatim as aligned CSR arrays (keys, members, offsets, ordinals). */
Size
sift_f2s_pair_bytes(const SiftScopePairMap *pm)
{
	if (pm->probe != NULL)
		return 0;
	return sizeof(int64) * (Size) pm->nkeys +
		sizeof(int64) * (Size) pm->nmembers +
		sizeof(uint64) * ((Size) pm->nmembers + 1) +
		sizeof(uint32) * (Size) pm->npairs;
}

SiftPairRef
sift_f2s_pair_share(const SiftScopePairMap *pm, void *page)
{
	SiftPairRef ref;

	sift_phase_visit(sift_resource_id(scope_pair_probe, f2s_pair_share_visits, count));
	if (pm->probe != NULL)
		ref = ((PairPages *) pm->probe->arg)->ref;
	else
	{
		int64	   *keys = (int64 *) page;
		int64	   *members = keys + pm->nkeys;
		uint64	   *offsets = (uint64 *) (members + pm->nmembers);
		uint32	   *ords = (uint32 *) (offsets + pm->nmembers + 1);

		ref = (SiftPairRef) {.nkeys = pm->nkeys,.nmembers = pm->nmembers,.npairs = pm->npairs,.packed = true};
		if (pm->nkeys > 0)
			memcpy(keys, pm->scope_keys, sizeof(int64) * (Size) pm->nkeys);
		if (pm->nmembers > 0)
			memcpy(members, pm->member_ids, sizeof(int64) * (Size) pm->nmembers);
		memcpy(offsets, pm->offsets, sizeof(uint64) * ((Size) pm->nmembers + 1));
		if (pm->npairs > 0)
			memcpy(ords, pm->key_ordinals, sizeof(uint32) * (Size) pm->npairs);
		for (uint32 i = 0; i < pm->nmembers; i++)
		{
			const uint64 first = pm->offsets[i];
			const uint64 end = pm->offsets[i + 1];

			ref.nsingle += end - first == 1;
			for (uint64 j = first + 1; j < end; j++)
				ref.repeat |= pm->key_ordinals[j] == pm->key_ordinals[j - 1];
		}
		ref.has_multi = sift_spm_first_multi(pm, &ref.first_multi);
	}
	ref.from_btree = pm->from_btree;
	return ref;
}

SiftScopePairMap *
sift_f2s_pair_pages(SiftScopeSpool *pairs, SiftScopeSpool *keys, bool multiset)
{
	PairPages  *p = new_pages();
	SiftScopePairMap *pm = palloc(sizeof(*pm));
	int64		id, key, prev = 0;
	Span		span = {0};

	sift_phase_visit(sift_resource_id(scope_pair_probe, f2s_pair_pages_visits, count));
	while (sift_scope_spool_next(keys, &key, &id))
	{
		if (!p->ref.nkeys || prev != key)
			append_key(p, key);
		prev = key;
	}
	finish_keys(p);
	*pm = view(p);
	while (sift_scope_spool_next(pairs, &id, &key))
	{
		if (p->ref.npairs == 0 || id != span.id)
		{
			if (p->ref.npairs)
				append_member(p, span);
			span = (Span) {.id = id,.first = p->ref.npairs};
		}
		else if (prev == key)
		{
			if (!multiset)
				continue;
			p->ref.repeat = true;
		}
		prev = key;
		int32		ord = sift_spm_key_ordinal(pm, key);

		SIFT_INVARIANT(ord >= 0, "scope pair missing from key directory");
		append_ord(p, ord);
		span.end = p->ref.npairs;
	}
	if (p->ref.npairs)
		append_member(p, span);
	finish_pages(p);
	*pm = view(p);
	return pm;
}

static bool
member_leads(Oid btree, AttrNumber member)
{
	Relation	ix = index_open(btree, AccessShareLock);
	bool		leads = ix->rd_index->indkey.values[0] == member;

	index_close(ix, NoLock);
	return leads;
}

SiftScopePairMap *
sift_f2s_build_pairs(Relation heap, Relation index, const SiftF2ScopeCfg *sc, Snapshot snap, SiftKeyMap *km)
{
	Relation	rel;
	AttrNumber	member, key;
	const Oid	btree = sift_scope_relation_index(heap, index, sc->spec, &rel, &member, &key);
	const bool	leads = sc->spec->joined == NULL && sift_f2s_mem_map(sc->mem) == NULL &&
		sift_f2s_int_type(TupleDescAttr(rel->rd_att, member - 1)->atttypid) && member_leads(btree, member);
	SiftScopePairMap *pm;

#ifdef SIFT_TESTING
	const BufferUsage io = pgBufferUsage;
	const uint64 wal = pgWalUsage.wal_bytes;
	const double stats = rel->rd_rel->reltuples;
#endif

	table_close(rel, NoLock);
	pm = sift_f2s_load_pairs(heap, index, sc, snap, km, true);
	pm->from_btree = leads;
#ifdef SIFT_TESTING
	pair_work(pm, &io, wal, stats);
#endif
	return pm;
}
