/*
 * test/unit/col/f2/scope/chunk_fixture.h - local chunk-packing stand-ins shared by
 * col/f2/scope/chunk_part_4gb.c and col/f2/scope/chunk_reuse.c: disabled parallel
 * pool, hot sub-chunk cache misses, MockPart bounded section reader, and StringInfo
 * write callbacks.
 */
#ifndef SIFT_TEST_UNIT_SCOPE_CHUNK_FIXTURE_H
#define SIFT_TEST_UNIT_SCOPE_CHUNK_FIXTURE_H

#include "col/f2/scope/hot_cache.h"
#include "test/common/check.h"

bool
sift_par_pool_usable(void)
{
	return false;
}

uint32
sift_f2_rel_hash(Relation rel)
{
	(void) rel;
	return 1;
}

const char *
sift_scope_hot_sub_get(const ScopeHotSubKey *key, uint32 *len)
{
	(void) key;
	(void) len;
	return NULL;
}

bool
sift_scope_hot_sub_copy(const ScopeHotSubKey *key, uint32 off, uint32 len, uint32 expect_total, char *dst)
{
	(void) key;
	(void) off;
	(void) len;
	(void) expect_total;
	(void) dst;
	return false;
}

bool
sift_scope_hot_sub_put(const ScopeHotSubKey *key, uint32 relhash, const char *bytes, uint32 len)
{
	(void) key;
	(void) relhash;
	(void) bytes;
	(void) len;
	return false;
}

typedef struct MockPart
{
	SiftPart	part;
	SiftSecDirEntry sec;
	const char *data;
} MockPart;

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	const MockPart *mp = (const MockPart *) part;

	return tag == SEC_SCOPE_HDR ? &mp->sec : NULL;
}

void
sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
							 uint64 off, uint64 len, void *out)
{
	const MockPart *mp = (const MockPart *) part;

	(void) rel;
	(void) sec;
	SIFT_CHECK(off <= mp->sec.len && len <= mp->sec.len - off);
	memcpy(out, mp->data + off, (size_t) len);
}

static void
si_append(void *arg, const void *bytes, uint64 n)
{
	appendBinaryStringInfo((StringInfo) arg, bytes, (int) n);
}

static void
si_write_at(void *arg, uint64 off, const void *bytes, uint64 n)
{
	StringInfo	si = arg;

	memcpy(si->data + off, bytes, (size_t) n);
}

#endif
