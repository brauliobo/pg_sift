/*
 * test/unit/core/cachebudget_o1.c - Verify O(1) incremental byte tracking in core/cachebudget.c
 * (zero O(N) MemoryContextMemAllocated(cache_root, true) walks during high churn) and safe auto-sizing.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "access/xact.h"
#include "utils/guc.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "test/common/bench.h"
#include "test/common/pgshim.h"

/* Real tree-structured MemoryContext shim that tracks recursive walks on cache_root. */
typedef struct FakeCtx
{
	MemoryContextData hdr;
	Size		live_chunks;
} FakeCtx;

static FakeCtx top_ctx = {.hdr = {.name = "TopMemoryContext"}};
MemoryContext TopMemoryContext = &top_ctx.hdr;
int			MaxConnections = 100;
ErrorContextCallback *error_context_stack;
sigjmp_buf *PG_exception_stack;

void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}

static uint64 root_tree_walks;
static uint64 total_nodes_walked;
static MemoryContext watched_root, watched_tracking;

static Size
ground_truth_bytes(MemoryContext cx)
{
	Size		sum;

	if (cx == NULL)
		return 0;
	sum = cx->mem_allocated;
	if (cx == watched_root)
		sum += ground_truth_bytes(watched_tracking) + TopMemoryContext->mem_allocated;
	for (MemoryContext ch = cx->firstchild; ch != NULL; ch = ch->nextchild)
		sum += ground_truth_bytes(ch);
	return sum;
}

static MemoryContext
fake_create_ctx(MemoryContext parent, const char *name, Size minsz, Size initsz, Size maxsz)
{
	FakeCtx    *c = calloc(1, sizeof(FakeCtx));

	SIFT_CHECK(c != NULL);
	c->hdr.name = name;
	c->hdr.mem_allocated = Max(initsz, (Size) 1024);
	c->hdr.parent = parent;
	if (parent != NULL)
	{
		c->hdr.nextchild = parent->firstchild;
		if (parent->firstchild != NULL)
			parent->firstchild->prevchild = &c->hdr;
		parent->firstchild = &c->hdr;
	}
	return &c->hdr;
}

static void
fake_set_parent(MemoryContext cx, MemoryContext new_parent)
{
	if (cx->parent != NULL)
	{
		if (cx->prevchild != NULL)
			cx->prevchild->nextchild = cx->nextchild;
		else
			cx->parent->firstchild = cx->nextchild;
		if (cx->nextchild != NULL)
			cx->nextchild->prevchild = cx->prevchild;
	}
	cx->parent = new_parent;
	cx->prevchild = NULL;
	if (new_parent != NULL)
	{
		cx->nextchild = new_parent->firstchild;
		if (new_parent->firstchild != NULL)
			new_parent->firstchild->prevchild = cx;
		new_parent->firstchild = cx;
	}
	else
		cx->nextchild = NULL;
}

static void
fake_delete_ctx(MemoryContext cx)
{
	while (cx->firstchild != NULL)
		fake_delete_ctx(cx->firstchild);
	while (cx->reset_cbs != NULL)
	{
		MemoryContextCallback *cb = cx->reset_cbs;

		cx->reset_cbs = cb->next;
		cb->func(cb->arg);
	}
	fake_set_parent(cx, NULL);
	if (cx == watched_tracking)
		watched_tracking = NULL;
	free(cx);
}

static void
fake_reset_ctx(MemoryContext cx)
{
	while (cx->reset_cbs != NULL)
	{
		MemoryContextCallback *cb = cx->reset_cbs;

		cx->reset_cbs = cb->next;
		cb->func(cb->arg);
	}
	while (cx->firstchild != NULL)
		fake_delete_ctx(cx->firstchild);
	cx->mem_allocated = 1024;
}

typedef struct FakeChunk
{
	MemoryContext cx;
	Size		sz;
} FakeChunk;

static FakeChunk *
fake_chunk_alloc(MemoryContext cx, Size sz)
{
	FakeChunk  *ch = calloc(1, sizeof(FakeChunk) + sz);

	SIFT_CHECK(ch != NULL);
	ch->cx = cx;
	ch->sz = sz;
	cx->mem_allocated += sz;
	((FakeCtx *) cx)->live_chunks++;
	return ch + 1;
}

static MemoryContext
fake_chunk_context(void *ptr)
{
	return ((FakeChunk *) ptr - 1)->cx;
}

static void
fake_chunk_free(void *ptr)
{
	FakeChunk  *ch = (FakeChunk *) ptr - 1;

	ch->cx->mem_allocated = ch->cx->mem_allocated > ch->sz ? ch->cx->mem_allocated - ch->sz : 0;
	if (((FakeCtx *) ch->cx)->live_chunks > 0)
		((FakeCtx *) ch->cx)->live_chunks--;
	free(ch);
}

static bool
fake_is_empty(MemoryContext cx)
{
	return cx->firstchild == NULL && ((FakeCtx *) cx)->live_chunks == 0;
}

static void
fake_register_cb(MemoryContext cx, MemoryContextCallback *cb)
{
	cb->next = cx->reset_cbs;
	cx->reset_cbs = cb;
}

static Size
fake_mem_allocated(MemoryContext cx, bool recurse)
{
	Size		sum;

	if (cx == NULL)
		return 0;
	if (recurse && cx == watched_root)
		root_tree_walks++;
	total_nodes_walked++;
	sum = cx->mem_allocated;
	if (recurse)
		for (MemoryContext ch = cx->firstchild; ch != NULL; ch = ch->nextchild)
			sum += fake_mem_allocated(ch, true);
	return sum;
}

static bool fail_alloc;

static void *
fake_mcxt_alloc_zero(MemoryContext cx, Size n)
{
	void	   *p;

	if (fail_alloc)
		pg_re_throw();
	p = fake_chunk_alloc(cx, n);

	SIFT_CHECK(p != NULL);
	return p;
}

static void
fake_hash_destroy(HTAB *hash)
{
	FakeChunk  *ch = (FakeChunk *) hash - 1;
	MemoryContext cx = ch->cx;

	free(ch);
	fake_delete_ctx(cx);
}

#define SlabContextCreate(parent, name, block, chunk) (watched_tracking = fake_create_ctx(parent, name, 0, block, block))
#define MemoryContextMemConsumed(cx, stats) ((stats)->totalspace = (cx)->mem_allocated)
#define AllocSetContextCreateInternal fake_create_ctx
#define hash_destroy fake_hash_destroy
#define MemoryContextSetParent fake_set_parent
#define MemoryContextDelete fake_delete_ctx
#define MemoryContextIsEmpty fake_is_empty
#define MemoryContextRegisterResetCallback fake_register_cb
#define MemoryContextMemAllocated fake_mem_allocated
#define MemoryContextAllocZero fake_mcxt_alloc_zero
#define GetMemoryChunkContext fake_chunk_context
#define GetMemoryChunkSpace(ptr) (((FakeChunk *) (ptr) - 1)->sz)
#define pfree fake_chunk_free
#define sift_cache_delete_context unit_sift_cache_delete_context
#define sift_cache_free unit_sift_cache_free

static MemoryContext dummy_container;
static uint64 tracking_probes, victim_probes, reset_probes;

#define SIFT_CACHE_PROBE(counter) (++counter)
#include "core/cachelimit.c"
#include "core/cachebudget.c"

#define DICT_TRIAL_MAX 4096
static void *dict_slot(HTAB *table, const void *key, HASHACTION action, bool *found);
static void *dict_alloc(Size bytes);

#undef MemoryContextAllocZero
#define MemoryContextAllocZero(cx, bytes) dict_alloc(bytes)
#define MemoryContextAlloc(cx, bytes) dict_alloc(bytes)
#define hash_search dict_slot
#include "col/dictcache.c"
#undef hash_search
#undef MemoryContextAlloc

static DictSlot slots[DICT_TRIAL_MAX];
static RelEnts relation;
static DictEnt entries[DICT_TRIAL_MAX];
static Unpin pins[DICT_TRIAL_MAX];
static int	nentries, npins;

static void *
dict_alloc(Size bytes)
{
	if (bytes == sizeof(Unpin))
		return &pins[npins++];
	SIFT_CHECK(bytes == sizeof(DictEnt));
	return &entries[nentries++];
}

static void *
dict_slot(HTAB *table, const void *key, HASHACTION action, bool *found)
{
	if (found)
		*found = !dlist_is_empty(&relation.ents);
	if (table == by_rel)
		return &relation;
	return &slots[((const DictKey *) key)->gen];
}

static void
test_dictionary_churn(int n)
{
	MemoryContext scan = fake_create_ctx(TopMemoryContext, "scan", 0, 1024, 1024);
	Size		before = sift_cache_total_bytes();

	cache = (HTAB *) slots;
	by_rel = (HTAB *) &relation;
	cache_cx = dummy_container;
	dlist_init(&relation.ents);
	nentries = npins = 0;
	tracking_probes = victim_probes = 0;
	sift_backend_cache_kb = 8192;
	for (int i = 0; i < n; i++)
	{
		DictKey		key = {.gen = i};
		MemoryContext cx = fake_create_ctx(scan, "dictionary", 0, 1024, 1024);

		entries[i] = (DictEnt) {0};
		SIFT_CHECK(sift_cache_room(1024));
		dict_insert(&key, cx, NULL, 1024, i < n / 2 ? scan : NULL);
	}
	{
		MemoryContext second = fake_create_ctx(scan, "second scan", 0, 1024, 1024);
		DictEnt    *e = &entries[n / 2];

		SIFT_CHECK(dict_victim() == e);
		dict_pin(e, second);
		dict_pin(e, scan);
		fake_delete_ctx(second);
		SIFT_CHECK(e->pins == 1 && dict_victim() == e + 1);
	}
	sift_backend_cache_kb = (before + 1023) / 1024;
	SIFT_CHECK(!sift_cache_room(1024));
	SIFT_CHECK(cache_bytes == (n / 2 + 1) * 1024 && dict_oldest(NULL) == UINT64_MAX);
	fake_delete_ctx(scan);
	SIFT_CHECK(sift_cache_room(0));
	SIFT_CHECK(cache_bytes == 0 && dlist_is_empty(&relation.ents));
	SIFT_CHECK(sift_cache_total_bytes() == ground_truth_bytes(watched_root));
	printf("%d entries: %llu tracking probes, %llu victim probes\n", n,
		   (unsigned long long) tracking_probes, (unsigned long long) victim_probes);
	SIFT_CHECKF(tracking_probes >= n && tracking_probes <= 16 * n,
				"%d entries: %llu tracking probes", n, (unsigned long long) tracking_probes);
	SIFT_CHECKF(victim_probes == 2 * n + 2, "%d entries: %llu victim probes", n, (unsigned long long) victim_probes);
	cache = by_rel = NULL;
	sift_backend_cache_kb = 4096;
}

#undef AllocSetContextCreateInternal
#undef hash_destroy
#undef MemoryContextSetParent
#undef MemoryContextDelete
#undef MemoryContextRegisterResetCallback
#undef MemoryContextMemAllocated
#undef MemoryContextAllocZero
#undef GetMemoryChunkSpace
#undef SIFT_CACHE_PROBE
#undef GetMemoryChunkContext
#undef pfree

void *guc_malloc(int elevel, size_t size) { (void) elevel; return malloc(size); }
int sift_xact_callback(XactCallback cb, void *arg) { return 0; }
void sift_mem_note_freed(Size freed) {}
void sift_mem_release_os(Size freed) {}
bool sift_mem_idle_trim_due(void) { return false; }
void sift_mem_trim_if_free(Size min_free) {}
void sift_mem_trim_os(void) {}
void sift_colz_thread_fini(void) {}
Size sift_mem_budget_bytes(SiftBudgetClass cls, int np, int no) { return 4 * 1024 * 1024; }
int sift_max_server_memory_usage = 0;
static Size server_room = SIZE_MAX;
bool sift_shm_backend_cache_reserve(Size bytes) { return bytes <= server_room; }
void sift_shm_register_cache_reclaim(void (*fn)(void)) { (void) fn; }
SiftMemAdmitState sift_shm_mem_pressure(Size extra) { (void) extra; return SIFT_ADMIT_OK; }
void DefineCustomIntVariable(const char *name, const char *short_desc, const char *long_desc,
							 int *valueAddr, int bootValue, int minValue, int maxValue,
							 GucContext context, int flags, GucIntCheckHook check_hook,
							 GucIntAssignHook assign_hook, GucShowHook show_hook) {}

/* Dummy cache holding up to 1024 child contexts under a container context. */
typedef struct DummyEnt
{
	MemoryContext cx;
	uint64		tick;
} DummyEnt;

static DummyEnt ents[1024];
static int	nents;

static uint64
dummy_oldest(void *ctx pg_attribute_unused())
{
	uint64		best = UINT64_MAX;

	for (int i = 0; i < nents; i++)
		if (ents[i].tick < best)
			best = ents[i].tick;
	return best;
}

static bool
dummy_evict_one(void *ctx pg_attribute_unused())
{
	int			victim = -1;

	for (int i = 0; i < nents; i++)
		if (victim < 0 || ents[i].tick < ents[victim].tick)
			victim = i;
	if (victim < 0)
		return false;
	sift_cache_delete_context(ents[victim].cx);
	ents[victim] = ents[--nents];
	return true;
}

static const SiftCacheKind dummy_kind = {"dummy_o1", dummy_oldest, dummy_evict_one, NULL};

static void
test_o1_churn_and_zero_drift(void)
{
	sift_backend_cache_kb = 4096;	/* 4 MiB = 512 entries of 8 KiB */
	backend_cache_explicit = true;
	watched_root = sift_cache_root_context();
	dummy_container = sift_cache_create_context("dummy container");
	sift_cache_register(&dummy_kind);

	/* Fill 400 child contexts (3.2 MiB) */
	for (int i = 0; i < 400; i++)
	{
		MemoryContext cx = fake_create_ctx(TopMemoryContext, "entry", 0, 8192, 65536);

		sift_cache_room(8192);
		sift_cache_adopt(cx);
		ents[nents++] = (DummyEnt) {cx, sift_cache_tick()};
		sift_cache_commit();
	}

	/* Measure walks during 500 high-churn insert + eviction cycles */
	root_tree_walks = 0;
	total_nodes_walked = 0;
	for (int i = 0; i < 500; i++)
	{
		MemoryContext cx = fake_create_ctx(TopMemoryContext, "entry", 0, 8192, 65536);

		SIFT_CHECK(sift_cache_room(8192));
		if (i % 2 == 0)
			sift_cache_adopt(cx);
		else
			fake_set_parent(cx, dummy_container);
		ents[nents++] = (DummyEnt) {cx, sift_cache_tick()};
		SIFT_CHECK(sift_cache_commit());
	}

	SIFT_CHECKF(root_tree_walks == 0,
				"500 cache insert/eviction cycles performed %llu full cache_root tree walks (expected 0)",
				(unsigned long long) root_tree_walks);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"drift detected: tracked=%zu vs actual=%zu",
				sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	SIFT_CHECKF(sift_cache_total_bytes() <= (Size) sift_backend_cache_kb * 1024,
				"total bytes %zu exceeded budget %zu",
				sift_cache_total_bytes(), (Size) sift_backend_cache_kb * 1024);

	sift_cache_kind_evict_all(&dummy_kind);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"post-evict-all drift: tracked=%zu vs actual=%zu",
				sift_cache_total_bytes(), ground_truth_bytes(watched_root));
}

static void
test_adopt_in_and_resync(void)
{
	MemoryContext cx = fake_create_ctx(TopMemoryContext, "resync_entry", 0, 4096, 65536);

	root_tree_walks = 0;
	sift_cache_adopt_in(cx, dummy_container);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after adopt_in: tracked=%zu actual=%zu",
				sift_cache_total_bytes(), ground_truth_bytes(watched_root));

	/* Simulate lazy in-place growth followed by sift_cache_resync_context() */
	cx->mem_allocated += 16384;
	sift_cache_resync_context(cx);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after resync: tracked=%zu actual=%zu",
				sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	SIFT_CHECKF(root_tree_walks == 0, "adopt_in + resync performed %llu full walks",
				(unsigned long long) root_tree_walks);

	sift_cache_delete_context(cx);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after delete: tracked=%zu actual=%zu",
				sift_cache_total_bytes(), ground_truth_bytes(watched_root));
}

/* an adoption that fails to allocate the entry that tracks the context leaves it where it was: a caller that catches the error frees it there */
static void
test_failed_adopt_leaves_context(void)
{
	MemoryContext cx = fake_create_ctx(TopMemoryContext, "unadopted", 0, 4096, 65536);
	volatile bool failed = false;
	TrackedEntry *spare = reserved_entry;

	reserved_entry = NULL;
	fail_alloc = true;
	PG_TRY();
	{
		sift_cache_adopt_in(cx, dummy_container);
	}
	PG_CATCH();
	{
		failed = true;
	}
	PG_END_TRY();
	fail_alloc = false;
	reserved_entry = spare;
	SIFT_CHECKF(failed && cx->parent == TopMemoryContext, "a failed adoption moved the context into the budget");
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after a failed adopt_in: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	sift_cache_adopt_in(cx, dummy_container);
	sift_cache_delete_context(cx);
}

static void
test_auto_cap_and_explicit_override(void)
{
	const uint64 mb = 1024ULL * 1024ULL;
	const uint64 gb = 1024ULL * mb;
	int			cap;
	int			val = 32 * 1024;
	void	   *extra = NULL;

	/* 512 MB host with 200 connections: 128 MB / 200 = 655 KB per backend (<= 25% RAM total) */
	cap = sift_cache_auto_cap_kb(32 * 1024, 512 * mb, 200);
	SIFT_CHECKF(cap == 655, "512MB/200conns expected 655 KB, got %d", cap);
	SIFT_CHECKF((uint64) cap * 1024 * 200 <= 512 * mb / 4, "512MB/200conns must stay <= 25%% RAM");

	/* 1 GB host with 200 connections: 256 MB / 200 = 1310 KB */
	cap = sift_cache_auto_cap_kb(32 * 1024, 1 * gb, 200);
	SIFT_CHECKF(cap == 1310, "1GB/200conns expected 1310 KB, got %d", cap);

	/* 4 GB host with 200 connections: 1 GB / 200 = 5242 KB */
	cap = sift_cache_auto_cap_kb(32 * 1024, 4 * gb, 200);
	SIFT_CHECKF(cap == 5242, "4GB/200conns expected 5242 KB, got %d", cap);

	/* 512 MB host with 1000 connections: hits 256 KB floor */
	cap = sift_cache_auto_cap_kb(32 * 1024, 512 * mb, 1000);
	SIFT_CHECKF(cap == 256, "512MB/1000conns expected floor 256 KB, got %d", cap);

	/* 64 GB host with 200 connections: 16 GB / 200 = 83886 KB -> keeps full 32 MB default */
	cap = sift_cache_auto_cap_kb(32 * 1024, 64 * gb, 200);
	SIFT_CHECKF(cap == 32 * 1024, "64GB/200conns expected full 32768 KB, got %d", cap);

	/* Verify check/assign hooks distinguish PGC_S_DEFAULT from explicit user SET */
	SIFT_CHECK(backend_cache_check(&val, &extra, PGC_S_DEFAULT));
	backend_cache_assign(val, extra);
	SIFT_CHECK(!backend_cache_explicit);
	free(extra);
	extra = NULL;

	/* Even with huge MaxConnections, explicit SET preserves exact configured limit */
	MaxConnections = 100000;
	sift_backend_cache_kb = 32 * 1024;
	SIFT_CHECKF(sift_cache_limit_bytes() < (Size) 32 * 1024 * 1024,
				"default GUC with extreme MaxConnections must auto-cap (got %zu)",
				sift_cache_limit_bytes());

	SIFT_CHECK(backend_cache_check(&val, &extra, PGC_S_SESSION));
	backend_cache_assign(val, extra);
	SIFT_CHECK(backend_cache_explicit);
	SIFT_CHECKF(sift_cache_limit_bytes() == (Size) 32 * 1024 * 1024,
				"explicit SET must preserve exact 32 MiB limit (got %zu)",
				sift_cache_limit_bytes());
	free(extra);
}

static void
test_queue(void)
{
	SiftPinLru q = {0};
	SiftLruHold slots[256] = {0};

	for (int i = 0; i < lengthof(slots); i++)
	{
		slots[i].queue = &q;
		sift_lru_add(&q, &slots[i].node, false);
		sift_lru_hold(&slots[i]);
		sift_lru_hold(&slots[i]);
	}
	SIFT_CHECK(sift_lru_first(&q, SiftLruHold, node) == NULL);
	for (int i = 0; i < lengthof(slots); i++)
		sift_lru_release(&slots[i]);
	SIFT_CHECK(sift_lru_first(&q, SiftLruHold, node) == NULL);
	for (int i = 1; i < lengthof(slots); i += 2)
		sift_lru_release(&slots[i]);
	sift_lru_release_all(&q);
	SIFT_CHECK(dlist_is_empty(&q.held));
	for (int i = 0; i < lengthof(slots); i++)
	{
		SiftLruHold *h = sift_lru_first(&q, SiftLruHold, node);

		SIFT_CHECK(h == &slots[(2 * i + 1) % lengthof(slots) - (i >= lengthof(slots) / 2)]);
		dlist_delete(&h->node);
	}
	SIFT_CHECK(dlist_is_empty(&q.eligible));
}

static void
test_reset_batch(void)
{
	MemoryContext owner = sift_cache_create_context("batch");
	MemoryContext children[256];

	for (int i = 0; i < lengthof(children); i++)
	{
		children[i] = fake_create_ctx(TopMemoryContext, "child", 0, 4096, 65536);
		sift_cache_adopt_in(children[i], owner);
	}
	reset_probes = 0;
	for (int i = 0; i < lengthof(children); i++)
		fake_reset_ctx(children[i]);
	SIFT_CHECK(sift_cache_total_bytes() == ground_truth_bytes(watched_root));
	SIFT_CHECK(reset_probes == lengthof(children));
	sift_cache_delete_context(owner);
}

static void
test_reset_and_post_track_pfree_drift(void)
{
	MemoryContext cont = sift_cache_create_context("reset_container");
	MemoryContext e1 = fake_create_ctx(TopMemoryContext, "reset_entry", 0, 4096, 65536);
	MemoryContext e2 = fake_create_ctx(TopMemoryContext, "pfree_entry", 0, 4096, 65536);
	MemoryContext child;
	FakeChunk  *ch1,
			   *ch2;

	root_tree_walks = 0;
	sift_cache_adopt_in(e1, cont);
	sift_cache_adopt_in(e2, cont);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"setup drift: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));

	/* Post-track growth followed by sift_cache_free must resync without undercounting te->accounted. */
	ch1 = fake_chunk_alloc(e2, 8192);
	ch2 = fake_chunk_alloc(e2, 8192);
	sift_cache_free(ch1);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"post-track pfree drift: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	sift_cache_free(ch2);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"second post-track pfree drift: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));

	/* Post-track grandchild attach followed by sift_cache_delete_context must not corrupt ancestor accounted bytes. */
	child = fake_create_ctx(e2, "post_track_grandchild", 0, 16384, 65536);
	sift_cache_delete_context(child);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"post-track grandchild delete drift: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));

	/* MemoryContextReset on a tracked entry preserves its keeper block and re-arms tracking. */
	e1->mem_allocated += 12288;
	fake_reset_ctx(e1);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after entry reset: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	e1->mem_allocated += 8192;
	sift_cache_resync_context(e1);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after post-reset entry growth: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));

	/* MemoryContextReset on a tracked container must NOT drop the container or lose future allocations/children. */
	cont->mem_allocated += 8192;
	(void) sift_cache_total_bytes();
	fake_reset_ctx(cont);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after container reset: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	cont->mem_allocated += 4096;
	e1 = fake_create_ctx(TopMemoryContext, "post_reset_child", 0, 8192, 65536);
	sift_cache_adopt_in(e1, cont);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after adopt into reset container: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	SIFT_CHECKF(root_tree_walks == 0, "reset/pfree checks performed %llu full walks", (unsigned long long) root_tree_walks);

	sift_cache_delete_context(cont);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after reset_container delete: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
}

static void
test_reparenting_accounting(void)
{
	MemoryContext c1 = sift_cache_create_context("reparent_c1");
	MemoryContext c2 = sift_cache_create_context("reparent_c2");
	MemoryContext e1 = fake_create_ctx(TopMemoryContext, "rp_e1", 0, 4096, 65536);
	MemoryContext e2 = fake_create_ctx(TopMemoryContext, "rp_e2", 0, 8192, 65536);
	MemoryContext e3 = fake_create_ctx(TopMemoryContext, "rp_e3", 0, 6144, 65536);
	MemoryContext e4 = fake_create_ctx(TopMemoryContext, "rp_e4", 0, 5120, 65536);
	MemoryContext gc = fake_create_ctx(TopMemoryContext, "rp_gc", 0, 3072, 65536);

	root_tree_walks = 0;
	sift_cache_adopt_in(e1, c1);
	sift_cache_adopt_in(e2, c1);	/* e2 is c1->last_head */
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"reparent setup: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));

	/* Move last_head e2 from c1 -> c2 with in-place growth, then add a new child to c1. */
	e2->mem_allocated += 4096;
	sift_cache_adopt_in(e2, c2);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after c1->c2 reparent: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	sift_cache_adopt_in(e3, c1);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after new child in c1: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));

	/* Reparent tracked entry out of budget via sift_cache_adopt_in, then back in, then out and delete. */
	sift_cache_adopt_in(e2, TopMemoryContext);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after adopt out of budget: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	sift_cache_adopt_in(e2, c2);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after re-adopt back into c2: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	sift_cache_adopt_in(e2, TopMemoryContext);
	fake_delete_ctx(e2);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after delete of detached entry: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));

	/* Reparent grandchild into tracked entry e1 and then out to c2. */
	sift_cache_adopt_in(gc, e1);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after adopt grandchild into entry: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	sift_cache_adopt_in(gc, c2);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after move grandchild to c2: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));

	/* Raw MemoryContextSetParent out of budget (both last_head and non-last_head). */
	sift_cache_adopt_in(e4, c1);	/* e4 is now c1->last_head */
	fake_set_parent(e4, TopMemoryContext);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after raw reparent of last_head out: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	fake_set_parent(e1, TopMemoryContext);
	cache_reconcile();
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after raw reparent of mid-list entry + reconcile: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	fake_delete_ctx(e4);
	fake_delete_ctx(e1);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after deleting raw-reparented entries: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	SIFT_CHECKF(root_tree_walks == 0, "reparent checks performed %llu full walks", (unsigned long long) root_tree_walks);

	sift_cache_delete_context(c1);
	sift_cache_delete_context(c2);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after reparent cleanup: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
}

static void
test_container_overflow_past_cap(void)
{
	const int	total = CACHE_MAX_CONTAINERS + 24;
	MemoryContext extra[CACHE_MAX_CONTAINERS + 24];
	MemoryContext child_a,
				  child_b;

	root_tree_walks = 0;
	for (int i = 0; i < total; i++)
		extra[i] = sift_cache_create_context("overflow_cont");
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after %d containers: tracked=%zu actual=%zu", total, sift_cache_total_bytes(), ground_truth_bytes(watched_root));

	/* Adopt entries into overflow containers past CACHE_MAX_CONTAINERS (64). */
	child_a = fake_create_ctx(TopMemoryContext, "ovf_child_a", 0, 12288, 65536);
	child_b = fake_create_ctx(TopMemoryContext, "ovf_child_b", 0, 16384, 65536);
	sift_cache_adopt_in(child_a, extra[CACHE_MAX_CONTAINERS + 5]);
	sift_cache_adopt_in(child_b, extra[total - 1]);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after overflow adopt: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));

	/* Reset an overflow container and verify it stays tracked for future children. */
	fake_reset_ctx(extra[CACHE_MAX_CONTAINERS + 5]);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after overflow container reset: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	child_a = fake_create_ctx(TopMemoryContext, "ovf_child_post_reset", 0, 8192, 65536);
	sift_cache_adopt_in(child_a, extra[CACHE_MAX_CONTAINERS + 5]);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after overflow post-reset adopt: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	SIFT_CHECKF(root_tree_walks == 0, "overflow container checks performed %llu full walks", (unsigned long long) root_tree_walks);

	for (int i = 0; i < total; i++)
		sift_cache_delete_context(extra[i]);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after deleting all %d containers: tracked=%zu actual=%zu", total, sift_cache_total_bytes(), ground_truth_bytes(watched_root));
}

static void
test_destroy_hash_resyncs_survivor(void)
{
	MemoryContext entry = fake_create_ctx(TopMemoryContext, "hash_owner", 0, 4096, 65536);
	MemoryContext hcxt;

	sift_cache_adopt_in(entry, dummy_container);
	hcxt = fake_create_ctx(entry, "dynahash", 0, 16384, 65536);
	sift_cache_destroy_hash((HTAB *) fake_chunk_alloc(hcxt, 8192));
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after destroy_hash: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	sift_cache_delete_context(entry);
}

#ifndef USE_ASSERT_CHECKING
static void
register_dummy_cb(void *arg)
{
	(void) arg;
	sift_cache_register(&dummy_kind);
}
#endif

static void
test_register_many_kinds(void)
{
	static SiftCacheKind extra[SIFT_CACHE_MAX_KINDS];
	int			before = nkinds;
	int			fill = SIFT_CACHE_MAX_KINDS - before;
	uint64		evicted = 0;

	SIFT_CHECKF(SIFT_CACHE_MAX_KINDS >= 128, "expected SIFT_CACHE_MAX_KINDS >= 128, got %d", SIFT_CACHE_MAX_KINDS);
	for (int i = 0; i < fill; i++)
	{
		extra[i] = (SiftCacheKind) {"extra", dummy_oldest, dummy_evict_one, NULL};
		sift_cache_register(&extra[i]);
	}
	SIFT_CHECKF(nkinds == SIFT_CACHE_MAX_KINDS && nkinds > 48, "at_limit: expected %d registered kinds, got %d", SIFT_CACHE_MAX_KINDS, nkinds);
	for (int i = 0; i < nkinds; i++)
		SIFT_CHECK(sift_cache_kind_at(i, &evicted) != NULL);
	SIFT_CHECK(sift_cache_kind_at(nkinds, &evicted) == NULL);
#ifndef USE_ASSERT_CHECKING
	{
		bool		ok = pgshim_try(register_dummy_cb, NULL);

		SIFT_CHECKF(!ok, "over_limit: expected sift_cache_register past %d to fail", SIFT_CACHE_MAX_KINDS);
		SIFT_CHECK(nkinds == SIFT_CACHE_MAX_KINDS);
	}
#endif
	sift_cache_discard_all();
}

typedef struct NestedDelArg
{
	MemoryContext sibling;
	MemoryContextCallback cb;
} NestedDelArg;

static void
nested_del_cb(void *arg)
{
	NestedDelArg *nd = arg;

	if (nd->sibling != NULL)
	{
		MemoryContext s = nd->sibling;

		nd->sibling = NULL;
		sift_cache_delete_context(s);
	}
}

static void
test_nested_delete_during_reset_cb(void)
{
	MemoryContext cont = sift_cache_create_context("nested_del_cont");
	MemoryContext e1 = fake_create_ctx(TopMemoryContext, "nd_e1", 0, 4096, 65536);
	MemoryContext e2 = fake_create_ctx(TopMemoryContext, "nd_e2", 0, 4096, 65536);
	NestedDelArg nd = {.sibling = e2};

	sift_cache_adopt_in(e1, cont);
	sift_cache_adopt_in(e2, cont);	/* e2 is cont->last_head, e2->nextchild == e1 */
	nd.cb = (MemoryContextCallback) {nested_del_cb, &nd, NULL};
	/* Registered after entry_reset_cb so it fires first during delete, mimicking gbuf_gone -> evict. */
	fake_register_cb(e1, &nd.cb);
	sift_cache_delete_context(e1);
	SIFT_CHECKF(sift_cache_total_bytes() == ground_truth_bytes(watched_root),
				"after nested delete in reset cb: tracked=%zu actual=%zu", sift_cache_total_bytes(), ground_truth_bytes(watched_root));
	sift_cache_delete_context(cont);
}

static void
test_server_cap_refusal_evicts(void)
{
	MemoryContext cx = fake_create_ctx(TopMemoryContext, "cap_refuse", 0, 16384, 65536);

	SIFT_CHECK(sift_cache_room(16384));
	sift_cache_adopt(cx);
	ents[nents++] = (DummyEnt) {cx, sift_cache_tick()};
	SIFT_CHECK(sift_cache_commit());
	SIFT_CHECK(nents == 1);

	sift_max_server_memory_usage = 64;
	SIFT_CHECK(sift_cache_commit());
	server_room = sift_cache_total_bytes();
	SIFT_CHECK(!sift_cache_room(1));
	SIFT_CHECKF(nents == 0, "denied server cache growth must evict unpinned entries (left %d)", nents);
	server_room = SIZE_MAX;
	sift_max_server_memory_usage = 0;
}

/* Context keys that land in the bucket of the first one (count buckets): the bucket comes from the context address, so crafted keys collide on every run */
static void
colliding_keys(MemoryContext *keys, int n, Size count)
{
	int			found = 0;

	for (uintptr_t k = 64; found < n; k += 64)
		if (found == 0 || entry_bucket((MemoryContext) k, count) == entry_bucket(keys[0], count))
			keys[found++] = (MemoryContext) k;
}

/* One bucket chain of three tracked entries and of two containers: each is found through the chain, a colliding absent key is not, and unlinking the middle, the head and the last entry keeps the chain linked */
static void
test_collided_bucket_chain(void)
{
	MemoryContext keys[4];
	TrackedEntry *te[3];
	CacheContainer cc[2] = {0};

	SIFT_CHECK(buckets == NULL && ntracked == 0 && container_buckets == NULL);
	colliding_keys(keys, lengthof(keys), 64);
	nbuckets = container_capacity = 64;
	buckets = fake_mcxt_alloc_zero(TopMemoryContext, nbuckets * sizeof(*buckets));
	container_buckets = fake_mcxt_alloc_zero(TopMemoryContext, container_capacity * sizeof(*container_buckets));
	for (int i = 0; i < 3; i++)
	{
		te[i] = fake_mcxt_alloc_zero(TopMemoryContext, sizeof(TrackedEntry));
		te[i]->cx = keys[i];
		link_entry(te[i], buckets, nbuckets);
		ntracked++;
	}
	SIFT_CHECK(te[2]->next_hash == te[1] && te[1]->next_hash == te[0] && te[0]->next_hash == NULL);
	for (int i = 0; i < 3; i++)
		SIFT_CHECK(find_any_tracked_entry(keys[i]) == te[i]);
	SIFT_CHECK(find_any_tracked_entry(keys[3]) == NULL);
	release_tracking_entry(te[1]);
	SIFT_CHECK(find_any_tracked_entry(keys[1]) == NULL && find_any_tracked_entry(keys[0]) == te[0]);
	release_tracking_entry(te[2]);
	SIFT_CHECK(buckets[entry_bucket(keys[0], nbuckets)] == te[0] && te[0]->prev_hash == &buckets[entry_bucket(keys[0], nbuckets)]);
	release_tracking_entry(te[0]);
	SIFT_CHECK(buckets == NULL && nbuckets == 0 && ntracked == 0);

	cc[0].cx = keys[0];
	cc[1].cx = keys[1];
	cc[1].reset_cx = keys[2];
	container_link(&cc[0]);
	container_link(&cc[1]);
	SIFT_CHECK(container_lookup(keys[0]) == &cc[0] && container_lookup(keys[1]) == &cc[1]);
	SIFT_CHECK(container_lookup(keys[2]) == &cc[1] && container_lookup(keys[3]) == NULL);
	fake_chunk_free(container_buckets);
	container_buckets = NULL;
	container_capacity = 0;
}

int
main(void)
{
	test_collided_bucket_chain();
	test_o1_churn_and_zero_drift();
	test_adopt_in_and_resync();
	test_destroy_hash_resyncs_survivor();
	test_queue();
	test_reset_batch();
	test_reset_and_post_track_pfree_drift();
	test_reparenting_accounting();
	test_container_overflow_past_cap();
	test_failed_adopt_leaves_context();
	test_auto_cap_and_explicit_override();
	sift_cache_register(&dict_kind);
	for (int n = 256; n <= DICT_TRIAL_MAX; n *= 4)
		test_dictionary_churn(n);
	test_register_many_kinds();
	test_nested_delete_during_reset_cb();
	test_server_cap_refusal_evicts();
	return sift_check_summary();
}
