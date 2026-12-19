/*
 * test/unit/col/f2/gbuf_wide_slice.c - wide-table granule loading in gbuf.c allocates per-column slices instead of monolithic gd->data_len (avoiding 1 GiB MaxAllocSize crash).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "core/limits.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "utils/hsearch.h"

struct HTAB
{
	Size		keysize;
	Size		entrysize;
	long		cap;
	char	   *data;
	bool	   *used;
};

HTAB *
hash_create(const char *tabname, long nelem, const HASHCTL *info, int flags)
{
	HTAB	   *h = calloc(1, sizeof(HTAB));

	(void) tabname;
	(void) flags;
	h->keysize = info->keysize;
	h->entrysize = info->entrysize;
	h->cap = Max(nelem, 64);
	h->data = calloc((size_t) h->cap, h->entrysize);
	h->used = calloc((size_t) h->cap, sizeof(bool));
	return h;
}

void *
hash_search(HTAB *hashp, const void *keyPtr, HASHACTION action, bool *foundPtr)
{
	long		free_slot = -1;

	for (long i = 0; i < hashp->cap; i++)
	{
		if (hashp->used[i])
		{
			void	   *ent = hashp->data + (size_t) i * hashp->entrysize;

			if (memcmp(ent, keyPtr, hashp->keysize) == 0)
			{
				if (foundPtr != NULL)
					*foundPtr = true;
				if (action == HASH_REMOVE)
					hashp->used[i] = false;
				return ent;
			}
		}
		else if (free_slot < 0)
			free_slot = i;
	}
	if (foundPtr != NULL)
		*foundPtr = false;
	if (action == HASH_ENTER && free_slot >= 0)
	{
		void	   *ent = hashp->data + (size_t) free_slot * hashp->entrysize;

		hashp->used[free_slot] = true;
		memset(ent, 0, hashp->entrysize);
		memcpy(ent, keyPtr, hashp->keysize);
		return ent;
	}
	return NULL;
}

#include "col/f2/gbuf/gbuf.c"
#include "col/f2/gbuf/slice.c"
#include "col/f2/gpu/chunk.c"

static int	retire_calls;
static MemoryContext retired_cx;
static MemoryContext adopted_parent;

void
sift_cache_register(const SiftCacheKind *kind)
{
	(void) kind;
}

void
sift_f2_invalidator_register(void (*fn) (uint32))
{
	(void) fn;
}

MemoryContext
sift_cache_create_context(const char *name)
{
	(void) name;
	return CurrentMemoryContext;
}

void
sift_cache_retire_context(MemoryContext cx)
{
	retire_calls++;
	retired_cx = cx;
}

void
sift_cache_adopt_in(MemoryContext cx, MemoryContext parent)
{
	(void) cx;
	adopted_parent = parent;
}

_Thread_local SiftScope *sift_scope;

bool
sift_gpu_blob_unwrap(const uint8 *blob, uint32 blen, StringInfo out, const char **why)
{
	return true;
}

void sift_f2_gbuf_track_xact(SiftF2GranuleBuf *gb) { (void) gb; }
void sift_f2_gbuf_untrack_xact(SiftF2GranuleBuf *gb) { (void) gb; }
void sift_f2_pin_track_xact(SiftF2PartPin *pin) { (void) pin; }
void sift_f2_pin_untrack_xact(SiftF2PartPin *pin) { (void) pin; }

int64_t		sift_limit_eff[SIFT_LIM_COUNT];
int			sift_backend_cache_kb = 0;
MemoryContext TopTransactionContext = (MemoryContext) 1;

static SiftGranuleHeader *mock_hdr;
static uint32 mock_hdrlen;
static uint32 mock_chunk_len;
static uint32 mock_sec_off = 4096;
static SiftSecDirEntry mock_gs;
static int	read_bytes_calls;
static int	read_ranges_calls;
static uint64 total_bytes_read;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return CurrentMemoryContext;
}

void
sift_mem_release_os(Size freed)
{
}

Size
MemoryContextMemAllocated(MemoryContext context, bool recurse)
{
	return pgshim_live_bytes();
}

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	return tag == SEC_GRANULES ? &mock_gs : NULL;
}

static void
fill_mock_bytes(uint64 off, uint32 len, char *dst)
{
	uint64		rel = off - mock_gs.off;

	if (rel < mock_hdrlen)
	{
		uint32		take = (uint32) Min((uint64) len, mock_hdrlen - rel);

		memcpy(dst, (const char *) mock_hdr + rel, take);
		if (take < len)
			memset(dst + take, 0x5A, len - take);
	}
	else
		memset(dst, 0x5A, len);
	total_bytes_read += len;
}

void
sift_part_read_bytes(Relation rel, const SiftPart *part, uint64 off, uint64 len, void *dst)
{
	read_bytes_calls++;
	fill_mock_bytes(off, (uint32) len, dst);
}

void
sift_part_read_ranges(Relation rel, const SiftPart *part, const SiftByteRange *ranges, int n, char *dst, SiftIoMode mode)
{
	read_ranges_calls++;
	for (int i = 0; i < n; i++)
		fill_mock_bytes(ranges[i].off, ranges[i].len, dst + ranges[i].dst_off);
}

void
sift_part_read_granule_into(Relation rel, const SiftPart *part, uint32 g, const bool *want, const SiftGranuleDesc *d, char *rec)
{
	/* Legacy monolithic path: would touch full rec[0..d->data_len). */
	memcpy(rec, mock_hdr, mock_hdrlen);
}

SiftGranuleView
sift_granule_open_part(Relation rel, const SiftPart *part, const char *rec, uint32 len, const SiftGranuleDesc *desc)
{
	return (SiftGranuleView) {.rec = rec,.len = len,.hdr = (const SiftGranuleHeader *) rec,.dict_rel = rel,.dict_part = part};
}

typedef struct LoadCallArg
{
	SiftF2PartPin *pin;
	const bool *want;
	bool		full;
	SiftF2GranuleBuf *out;
} LoadCallArg;

static void
run_load_call(void *arg)
{
	LoadCallArg *a = arg;

	a->out = a->full ? sift_f2_gbuf_load(NULL, NULL, a->pin, 0) : sift_f2_gbuf_load_cols(NULL, NULL, a->pin, 0, a->want);
}

static void
test_wide_granule_over_max_alloc(void)
{
	const uint16 ncols = 200;
	const uint32 nchunks = ncols + 1;
	const uint32 huge_data_len = (uint32) MaxAllocSize + (64U << 20);
	const uint32 stride = 5U << 20;	/* > 1 GiB across 201 chunks */
	SiftPart	part = {0};
	SiftGranuleDesc gd = {0};
	SiftF2PartPin pin = {0};
	bool		want[200] = {false};
	LoadCallArg call;
	SiftF2GranuleBuf *gb = NULL;
	size_t		before_live;
	bool		ok;

	mock_hdrlen = (uint32) (offsetof(SiftGranuleHeader, chunks) + nchunks * sizeof(SiftChunkRef));
	mock_chunk_len = 2048;
	mock_hdr = palloc0(mock_hdrlen);
	mock_hdr->magic = SIFT_GRANULE_MAGIC;
	mock_hdr->nrows = 128;
	mock_hdr->nchunks = nchunks;
	for (uint32 c = 0; c < nchunks; c++)
	{
		mock_hdr->chunks[c].off = MAXALIGN(mock_hdrlen) + c * stride;
		mock_hdr->chunks[c].len = mock_chunk_len;
	}
	mock_gs = (SiftSecDirEntry) {.tag = SEC_GRANULES,.off = mock_sec_off,.len = (uint64) huge_data_len + 4096};
	part.hdr.ncols = ncols;
	part.hdr.ngranules = 1;
	gd.nrows = 128;
	gd.data_off = 0;
	gd.data_len = huge_data_len;
	gd.flags = SIFT_GDESC_ALL_FROZEN;
	pin.part = &part;
	pin.gdir = &gd;
	pin.uncached = true;
	pin.refcnt = 1;

	/* Project only 2 of 200 columns on a >1 GiB granule: must NOT trip MaxAllocSize or allocate >1 MiB. */
	want[3] = true;
	want[197] = true;
	read_bytes_calls = read_ranges_calls = 0;
	total_bytes_read = 0;
	before_live = pgshim_live_bytes();

	call = (LoadCallArg) {.pin = &pin,.want = want,.full = false,.out = NULL};
	ok = pgshim_try(run_load_call, &call);
	gb = call.out;

	SIFT_CHECKF(ok && gb != NULL, "projected load on >1 GiB wide granule must not trip MaxAllocSize");
	if (gb != NULL)
	{
		size_t		delta = pgshim_live_bytes() - before_live;

		SIFT_CHECKF(delta < (1U << 20), "projected 2/200 col load allocated %zu bytes (expected < 1 MiB)", delta);
		SIFT_CHECKF(gb->view.chunks != NULL, "sliced gbuf must populate view.chunks");
		if (gb->view.chunks != NULL)
		{
			SIFT_CHECKF(gb->view.chunks[0] != NULL, "_tid slice must be loaded");
			SIFT_CHECKF(gb->view.chunks[4] != NULL, "wanted col 3 slice must be loaded");
			SIFT_CHECKF(gb->view.chunks[198] != NULL, "wanted col 197 slice must be loaded");
			SIFT_CHECKF(gb->view.chunks[1] == NULL && gb->view.chunks[100] == NULL, "unwanted col slices must remain NULL");
			SIFT_CHECKF((unsigned char) gb->view.chunks[4][0] == 0x5A, "loaded col 3 slice bytes must match");
		}
		SIFT_CHECKF(total_bytes_read < (64U << 10), "projected read touched %llu bytes (expected < 64 KiB)", (unsigned long long) total_bytes_read);
		pin.refcnt++;
		sift_f2_gbuf_unref(gb);
	}

	/* Full load (want == NULL) on the same >1 GiB wide granule: per-column slices must avoid MaxAllocSize crash. */
	before_live = pgshim_live_bytes();
	call = (LoadCallArg) {.pin = &pin,.want = NULL,.full = true,.out = NULL};
	ok = pgshim_try(run_load_call, &call);
	gb = call.out;

	SIFT_CHECKF(ok && gb != NULL, "full load on >1 GiB wide granule must not trip MaxAllocSize");
	if (gb != NULL)
	{
		size_t		delta = pgshim_live_bytes() - before_live;

		SIFT_CHECKF(delta < (2U << 20), "full per-column slice load allocated %zu bytes (expected < 2 MiB)", delta);
		SIFT_CHECKF(gb->view.chunks != NULL && gb->view.chunks[0] != NULL && gb->view.chunks[ncols] != NULL,
					"full load must populate all per-column slices");
		pin.refcnt++;
		sift_f2_gbuf_unref(gb);
	}

	pfree(mock_hdr);
	pgshim_reset();
}

static void
test_gpu_chunk_fill_sliced_gbuf(void)
{
	const uint16 ncols = 200;
	const uint32 nchunks = ncols + 1;
	const uint32 huge_data_len = (uint32) MaxAllocSize + (64U << 20);
	const uint32 stride = 5U << 20;	/* > 1 GiB across 201 chunks */
	SiftPart	part = {0};
	SiftGranuleDesc gd = {0};
	SiftF2PartPin pin = {0};
	bool		want[200] = {false};
	LoadCallArg call;
	SiftF2GranuleBuf *gb = NULL;
	SiftZone	z = {.min = 10,.max = 500,.nnull = 0,.flags = 0};
	SiftVkChunk out = {0};
	const char *why = NULL;
	uint32		lz4_hdr[2] = {SIFT_CC_ALG_LZ4, 4096};
	bool		ok;

	mock_hdrlen = (uint32) (offsetof(SiftGranuleHeader, chunks) + nchunks * sizeof(SiftChunkRef));
	mock_chunk_len = 2048;
	mock_hdr = palloc0(mock_hdrlen);
	mock_hdr->magic = SIFT_GRANULE_MAGIC;
	mock_hdr->nrows = 128;
	mock_hdr->nchunks = nchunks;
	for (uint32 c = 0; c < nchunks; c++)
	{
		mock_hdr->chunks[c].off = MAXALIGN(mock_hdrlen) + c * stride;
		mock_hdr->chunks[c].len = mock_chunk_len;
	}
	/* Col 3 (chunk 4): LZ4-compressed INT_FOR chunk at offset ~20 MiB past gb->rec. */
	mock_hdr->chunks[4].enc = SIFT_VK_ENC_INT_FOR;
	mock_hdr->chunks[4].flags = SIFT_CHUNK_ALL_VALID | SIFT_CHUNK_COMPRESSED;
	/* Col 197 (chunk 198): uncompressed INT_CONST chunk at offset ~990 MiB past gb->rec. */
	mock_hdr->chunks[198].enc = SIFT_VK_ENC_INT_CONST;
	mock_hdr->chunks[198].flags = SIFT_CHUNK_ALL_VALID;

	mock_gs = (SiftSecDirEntry) {.tag = SEC_GRANULES,.off = mock_sec_off,.len = (uint64) huge_data_len + 4096};
	part.hdr.ncols = ncols;
	part.hdr.ngranules = 1;
	gd.nrows = 128;
	gd.data_off = 0;
	gd.data_len = huge_data_len;
	gd.flags = SIFT_GDESC_ALL_FROZEN;
	pin.part = &part;
	pin.gdir = &gd;
	pin.uncached = true;
	pin.refcnt = 1;

	want[3] = true;
	want[197] = true;
	call = (LoadCallArg) {.pin = &pin,.want = want,.full = false,.out = NULL};
	ok = pgshim_try(run_load_call, &call);
	gb = call.out;
	SIFT_CHECKF(ok && gb != NULL && gb->view.chunks != NULL, "sliced gbuf must load");
	if (gb != NULL && gb->view.chunks != NULL)
	{
		/* Put a valid LZ4 wrapper header at the start of col 3's slice buffer. */
		memcpy(gb->chunk_slices[4], lz4_hdr, sizeof(lz4_hdr));
		ok = sift_gpu_chunk_fill(&gb->view, 3, SIFT_CELL_INT, &z, &out, &why);
		SIFT_CHECKF(ok, "sift_gpu_chunk_fill on LZ4 sliced col 3 failed: %s", why ? why : "unknown");
		SIFT_CHECKF(out.bytes == (const uint8 *) gb->view.chunks[4],
					"LZ4 sliced col 3 out.bytes must point to chunk slice, not v->rec + ref->off");
		SIFT_CHECKF((out.flags & SIFT_VK_CF_LZ4) != 0 && out.rawlen == 4096,
					"LZ4 sliced col 3 must read rawlen=4096 from slice header, got %u", out.rawlen);

		memset(&out, 0, sizeof(out));
		why = NULL;
		ok = sift_gpu_chunk_fill(&gb->view, 197, SIFT_CELL_INT, &z, &out, &why);
		SIFT_CHECKF(ok, "sift_gpu_chunk_fill on uncompressed sliced col 197 failed: %s", why ? why : "unknown");
		SIFT_CHECKF(out.bytes == (const uint8 *) gb->view.chunks[198],
					"uncompressed sliced col 197 out.bytes must point to chunk slice");

		pin.refcnt++;
		sift_f2_gbuf_unref(gb);
	}
	pfree(mock_hdr);
	pgshim_reset();
}

static void
test_pin_gone_clears_slot(void)
{
	SiftF2PartPin *pin = palloc0(sizeof(*pin));
	SiftF2PartPin *holder = NULL;
	SiftF2PinSlot slot = {0};

	dlist_init(&pin->holds);
	sift_f2_pin_slot_attach(pin, &slot, &holder);
	SIFT_CHECK(holder == pin && slot.pin == pin);
	pin_gone(pin);
	pfree(pin);
	SIFT_CHECK(holder == NULL && slot.pin == NULL);
	sift_f2_pin_slot_detach(&slot);
	SIFT_CHECK(holder == NULL);
	pgshim_reset();
}

static void
test_pin_uncache_retires_held_context(void)
{
	Oid			relid = 42;
	PinKey		key = {.locator = {.spcOid = 1663,.dbOid = 5,.relNumber = 42000},.part_gen = 7,.header_blk = 11,.schema_hash = 1};
	SiftF2PartPin *pin = palloc0(sizeof(SiftF2PartPin));
	PinEntry   *e;

	if (pins.by_key == NULL)
		pin_cache_init();
	pin->cx = (MemoryContext) palloc0(32);
	pin->refcnt = 1;
	e = hash_search(pins.by_key, &key, HASH_ENTER, NULL);
	e->key = key;
	e->relid = relid;
	e->relhash = 1;
	e->pin = pin;
	pin->entry = e;
	rel_list_link(pins.by_rel, relid, 1, &e->rel_node);

	retire_calls = 0;
	retired_cx = NULL;
	adopted_parent = NULL;
	sift_f2_pin_uncache(pin);
	SIFT_CHECKF(pin->uncached && pin->entry == NULL, "uncached pin must be detached from pin cache");
	SIFT_CHECKF(retire_calls == 1 && retired_cx == pin->cx, "uncached held pin must retire its context out of budget");
	SIFT_CHECKF(adopted_parent != TopTransactionContext, "uncached held pin must not be bound to TopTransactionContext");
	SIFT_CHECKF(!pin->on_xact_list, "retired pin must not be tracked on xact_pins");
	sift_f2_pin_release(pin);
	SIFT_CHECK(pin->refcnt == 0);
	pgshim_reset();
}

int
main(void)
{
	test_wide_granule_over_max_alloc();
	test_gpu_chunk_fill_sliced_gbuf();
	test_pin_gone_clears_slot();
	test_pin_uncache_retires_held_context();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
uint32 sift_chunk_validity_len(const SiftChunkRef *ref, int nrows) { pgshim_unreached("sift_chunk_validity_len"); }
const char * sift_index_ident(Relation index) { pgshim_unreached("sift_index_ident"); }
uint64 sift_lazy_granule_load(Relation rel, SiftLazyGranule *lg, const int *chunks, int n) { pgshim_unreached("sift_lazy_granule_load"); }
void sift_lazy_granule_open_desc(Relation rel, const SiftPart *part, uint32 g, const SiftGranuleDesc *gd, SiftLazyGranule *lg) { pgshim_unreached("sift_lazy_granule_open_desc"); }
SiftRowVer * sift_part_read_vers(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g) { pgshim_unreached("sift_part_read_vers"); }
void sift_throw(SiftErrCode code, const char *hint, const char *fmt,...) { pgshim_unreached("sift_throw"); }

bool sift_cache_commit(void) { pgshim_unreached("sift_cache_commit"); }
void sift_cache_delete_context(MemoryContext cx) { MemoryContextDelete(cx); }
Size sift_cache_limit_bytes(void) { pgshim_unreached("sift_cache_limit_bytes"); }
void sift_cache_resync_context(MemoryContext cx) { pgshim_unreached("sift_cache_resync_context"); }
Size sift_cache_scan_bytes(void) { pgshim_unreached("sift_cache_scan_bytes"); }
uint64 sift_cache_tick(void) { pgshim_unreached("sift_cache_tick"); }
