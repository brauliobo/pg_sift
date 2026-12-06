/*
 * test/unit/table/f2/lock/ovf_limits.c - boundary tests for OvfRoot chunk_dirs and hash capacity (table/f2/lock/ovf.c):
 *   1. Hash table capacity boundary (at_limit passes with O(1) lookup, over_limit returns NULL cleanly with 0 linear scan).
 *   2. Chunk directory boundary (at_limit fills last inline/dir chunk, over_limit returns NULL with 0 OOB writes).
 *   3. Physical OVF_ROOT_DIR_PAGES (248) chunk_dirs boundary under ASan: at_limit succeeds, over_limit rejects cleanly with 0 OOB writes.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"

static uint64 dsa_derefs;

#include "table/f2/lock/ovf.c"

enum
{
	SI = 3
};

char	   *sift_test_dsm_fail = NULL;
sigjmp_buf *PG_exception_stack = NULL;
ErrorContextCallback *error_context_stack = NULL;

void *
dsa_get_address(dsa_area *a, dsa_pointer p)
{
	dsa_derefs++;
	return (void *) p;
}

void
dsa_free(dsa_area *a, dsa_pointer p)
{
	free((void *) p);
}

static SiftRowLockKey
key_n(uint64 n)
{
	return (SiftRowLockKey) {.locator = {.spcOid = 1663,.dbOid = 5,.relNumber = 16384},.tid = (n << 16) | 1};
}

static SiftRowLockEntry *
try_add(SiftRowLockTable *t, uint64 n, bool *took_spare)
{
	SiftRowLockKey k = key_n(n);
	SiftRowLockEntry *e;

	*took_spare = false;
	if (!sift_rowlock_has_room(t, SI) && !sift_rowlock_stripe_at_cap(t, SI))
	{
		spare = (dsa_pointer) aligned_alloc(PG_CACHE_LINE_SIZE, sizeof(SiftRowLockChunk));
		pg_atomic_fetch_add_u32(&t->chunks_out, 1);
		*took_spare = true;
	}
	e = sift_rowlock_add(t, SI, &k);
	if (e != NULL)
		e->nholders = 1;
	return e;
}

static bool
drop_all(SiftRowLockEntry *e, void *arg)
{
	(void) e;
	(void) arg;
	return true;
}

static void
test_hash_cap_boundary(void)
{
	SiftRowLockTable *t = calloc(1, sizeof(SiftRowLockTable));
	uint32		max_ovf;
	uint32		total;
	SiftRowLockEntry *e;
	bool		took;
	double		per_find;

	ovf_test_max_dir_pages = OVF_ROOT_DIR_PAGES;
	ovf_test_max_hash_pages = 2;
	max_ovf = root_max_entries();
	total = SIFT_ROWLOCK_BUCKETS + max_ovf;
	area = (dsa_area *) t;
	owner = t;
	t->hdr[SI].overflow = InvalidDsaPointer;

	for (uint32 n = 0; n < total; n++)
	{
		e = try_add(t, n, &took);
		SIFT_CHECKF(e != NULL, "hash at_limit add %u/%u succeeds", n, total);
	}
	SIFT_CHECKF(!sift_rowlock_has_room(t, SI), "has_room is false at hash limit");
	SIFT_CHECKF(sift_rowlock_stripe_at_cap(t, SI), "stripe_at_cap is true at hash limit");
	SIFT_CHECKF(sift_rowlock_count(t, SI).in_chunks == max_ovf, "at_limit has %u overflow entries", max_ovf);

	/* over_limit: even if a spare is staged, sift_rowlock_add refuses cleanly without setting hash_full */
	spare = (dsa_pointer) aligned_alloc(PG_CACHE_LINE_SIZE, sizeof(SiftRowLockChunk));
	pg_atomic_fetch_add_u32(&t->chunks_out, 1);
	{
		SiftRowLockKey k_over = key_n(total);

		e = sift_rowlock_add(t, SI, &k_over);
	}
	SIFT_CHECKF(e == NULL, "over_limit add returns NULL cleanly");
	SIFT_CHECKF(sift_rowlock_has_spare(), "over_limit add does not consume spare");
	sift_rowlock_chunks_release();
	SIFT_CHECKF(sift_rowlock_count(t, SI).in_chunks == max_ovf, "count unchanged after over_limit");
	SIFT_CHECKF(((const OvfRoot *) dsa_get_address(area, t->hdr[SI].overflow))->hash_full == 0, "hash_full stays 0");

	/* O(1) lookup for all present and absent keys (no linear scan) */
	dsa_derefs = 0;
	for (uint32 n = 0; n < total; n++)
	{
		SiftRowLockKey k = key_n(n);
		SiftRowLockEntry *got = sift_rowlock_find(t, SI, &k);

		SIFT_CHECKF(got != NULL && got->key.tid == k.tid, "entry %u found", n);
	}
	per_find = (double) dsa_derefs / total;
	SIFT_CHECKF(per_find <= 8.0, "O(1) lookup at hash limit: %.2f derefs/find", per_find);

	dsa_derefs = 0;
	for (uint32 n = total; n < total + 256; n++)
	{
		SiftRowLockKey k = key_n(n);

		SIFT_CHECKF(sift_rowlock_find(t, SI, &k) == NULL, "absent key %u returns NULL", n);
	}
	per_find = (double) dsa_derefs / 256.0;
	SIFT_CHECKF(per_find <= 8.0, "O(1) miss at hash limit: %.2f derefs/find", per_find);

	/* Removing one entry frees capacity so a new entry succeeds */
	{
		SiftRowLockKey rem = key_n(SIFT_ROWLOCK_BUCKETS + 10);
		SiftRowLockKey k_new = key_n(total + 1);
		SiftRowLockEntry *re = sift_rowlock_find(t, SI, &rem);

		SIFT_CHECK(re != NULL);
		sift_rowlock_remove(t, SI, re);
		sift_rowlock_free_emptied();
		SIFT_CHECKF(!sift_rowlock_stripe_at_cap(t, SI), "stripe_at_cap clears after remove");
		e = try_add(t, total + 1, &took);
		SIFT_CHECKF(e != NULL, "add after remove succeeds");
		SIFT_CHECKF(sift_rowlock_find(t, SI, &k_new) == e, "new entry found");
	}

	sift_rowlock_sweep(t, SI, drop_all, NULL);
	sift_rowlock_chunks_release();
	SIFT_CHECKF(sift_rowlock_chunks_out(t) == 0, "all chunks released (%u left)", sift_rowlock_chunks_out(t));
	free(t);
}

static void
test_dir_cap_boundary(void)
{
	SiftRowLockTable *t = calloc(1, sizeof(SiftRowLockTable));
	uint32		max_ovf = OVF_ROOT_INLINE_CHUNKS * SIFT_ROWLOCK_CHUNK_ENTRIES;
	uint32		total = SIFT_ROWLOCK_BUCKETS + max_ovf;
	SiftRowLockEntry *e;
	bool		took;

	ovf_test_max_dir_pages = 0;
	ovf_test_max_hash_pages = OVF_ROOT_HASH_PAGES;
	area = (dsa_area *) t;
	owner = t;
	t->hdr[SI].overflow = InvalidDsaPointer;

	for (uint32 n = 0; n < total; n++)
	{
		e = try_add(t, n, &took);
		SIFT_CHECKF(e != NULL, "dir=0 at_limit add %u/%u succeeds", n, total);
	}
	SIFT_CHECKF(sift_rowlock_stripe_at_cap(t, SI), "stripe_at_cap is true at dir=0 chunk limit");

	spare = (dsa_pointer) aligned_alloc(PG_CACHE_LINE_SIZE, sizeof(SiftRowLockChunk));
	pg_atomic_fetch_add_u32(&t->chunks_out, 1);
	{
		SiftRowLockKey k_over = key_n(total);

		e = sift_rowlock_add(t, SI, &k_over);
	}
	SIFT_CHECKF(e == NULL, "dir=0 over_limit add returns NULL cleanly");
	sift_rowlock_chunks_release();

	{
		const OvfRoot *r = dsa_get_address(area, t->hdr[SI].overflow);

		SIFT_CHECKF(r->nchunks == OVF_ROOT_INLINE_CHUNKS && r->ndir_pages == 0, "nchunks=%u ndir_pages=%u unchanged", r->nchunks, r->ndir_pages);
	}
	sift_rowlock_sweep(t, SI, drop_all, NULL);
	sift_rowlock_chunks_release();
	SIFT_CHECKF(sift_rowlock_chunks_out(t) == 0, "dir=0 all chunks released (%u left)", sift_rowlock_chunks_out(t));
	free(t);
}

static void
test_physical_248_dir_pages_boundary(void)
{
	SiftRowLockTable *t = calloc(1, sizeof(SiftRowLockTable));
	OvfRoot    *r = aligned_alloc(PG_CACHE_LINE_SIZE, sizeof(SiftRowLockChunk));
	OvfChunkDirPage *last_dir = aligned_alloc(PG_CACHE_LINE_SIZE, sizeof(SiftRowLockChunk));
	SiftRowLockChunk *last_chunk = aligned_alloc(PG_CACHE_LINE_SIZE, sizeof(SiftRowLockChunk));
	OvfHashPage *hpage = aligned_alloc(PG_CACHE_LINE_SIZE, sizeof(SiftRowLockChunk));
	SiftRowLockEntry *e;
	SiftRowLockKey k_at = key_n(1);
	SiftRowLockKey k_over = key_n(2);

	ovf_test_max_dir_pages = OVF_ROOT_DIR_PAGES;
	ovf_test_max_hash_pages = OVF_ROOT_HASH_PAGES;
	area = (dsa_area *) t;
	owner = t;
	memset(r, 0, sizeof(*r));
	memset(last_dir, 0, sizeof(*last_dir));
	memset(last_chunk, 0, sizeof(*last_chunk));
	memset(hpage, 0, sizeof(*hpage));

	r->magic = OVF_ROOT_MAGIC;
	r->ndir_pages = OVF_ROOT_DIR_PAGES;
	r->nchunks = OVF_ROOT_INLINE_CHUNKS + OVF_ROOT_DIR_PAGES * OVF_DIR_CAP;
	r->nhash_pages = 1;
	r->nalloc_hash = 1;
	r->hash_pages[0] = (dsa_pointer) hpage;
	r->chunk_dirs[OVF_ROOT_DIR_PAGES - 1] = (dsa_pointer) last_dir;
	last_dir->chunks[OVF_DIR_CAP - 1] = (dsa_pointer) last_chunk;
	last_chunk->n = SIFT_ROWLOCK_CHUNK_ENTRIES - 1;
	r->nentries = SIFT_ROWLOCK_CHUNK_ENTRIES - 1;

	t->hdr[SI].table_n = SIFT_ROWLOCK_BUCKETS;
	t->hdr[SI].overflow = (dsa_pointer) r;
	pg_atomic_write_u32(&t->hdr[SI].total_n, SIFT_ROWLOCK_BUCKETS + r->nentries);

	/* at_limit: 63rd entry in chunk 254,207 (cid = 254,207) fits without allocating chunk_dirs[248] */
	SIFT_CHECKF(!sift_rowlock_stripe_at_cap(t, SI), "not at cap with 1 free slot in last chunk");
	e = sift_rowlock_add(t, SI, &k_at);
	SIFT_CHECKF(e != NULL && last_chunk->n == SIFT_ROWLOCK_CHUNK_ENTRIES, "at_limit 63rd entry in chunk_dirs[247] succeeds");

	/* over_limit: 254,209th chunk would index chunk_dirs[248] OOB; must return NULL with 0 OOB writes */
	SIFT_CHECKF(sift_rowlock_stripe_at_cap(t, SI), "stripe_at_cap is true at ndir_pages=248 full head chunk");
	spare = (dsa_pointer) aligned_alloc(PG_CACHE_LINE_SIZE, sizeof(SiftRowLockChunk));
	pg_atomic_fetch_add_u32(&t->chunks_out, 1);
	e = sift_rowlock_add(t, SI, &k_over);
	SIFT_CHECKF(e == NULL, "over_limit past chunk_dirs[248] returns NULL cleanly");
	SIFT_CHECKF(r->nchunks == OVF_ROOT_INLINE_CHUNKS + OVF_ROOT_DIR_PAGES * OVF_DIR_CAP && r->ndir_pages == OVF_ROOT_DIR_PAGES,
				"nchunks=%u ndir_pages=%u unchanged", r->nchunks, r->ndir_pages);
	sift_rowlock_chunks_release();

	free(hpage);
	free(last_chunk);
	free(last_dir);
	free(r);
	free(t);
}

int
main(void)
{
	test_hash_cap_boundary();
	test_dir_cap_boundary();
	test_physical_248_dir_pages_boundary();
	return sift_check_summary();
}
