#define SIFT_TESTING 1

#include "col/f2/scope/pack.c"
#include "col/f2/cube/int.h"
#include "port/pg_crc32c.h"
#include "test/common/check.h"

uint32
sift_crc32c(const void *data, Size len)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, data, len);
	FIN_CRC32C(crc);
	return crc;
}

/* The cold stream is packed on the backend's thread alone here: no pool, an eighth of 64 MB of maintenance memory */
int			max_parallel_maintenance_workers = 2;

bool
sift_par_pool_usable(void)
{
	return false;
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return (Size) (64 << 20) / Max(nparticipants * noperators, 1);
}

static void
check_chunk_planes_and_pack(void)
{
	SiftEmit	em = {0};
	SiftKeyRec	rec = {0};
	StringInfoData raw,
				packed;
	ScopeChunkTreeHdr hdr;
	char		src[256],
				tmp[256],
				dst[256];
	ScopePlaneSpan span = {.off = 16, .nrec = 12, .width = 16};

	SIFT_CHECK(SCOPE_PACK_LEVEL == 19);
	for (uint32 i = 0; i < sizeof(src); i++)
		src[i] = (char) (i * 17 + 3);
	SIFT_CHECK(sift_scope_chunk_planes(tmp, src, 0, sizeof(src), &span, 1, true));
	SIFT_CHECK(sift_scope_chunk_planes(dst, tmp, 0, sizeof(src), &span, 1, false));
	SIFT_CHECK(memcmp(src, dst, sizeof(src)) == 0);

	initStringInfo(&raw);
	em.hdr.nkeys = 1;
	em.hdr.time_leaf = -1;
	sift_emit_object(&raw, NULL, &em, &rec, 1);
	sift_f2_scope_pack(&raw, &packed);
	SIFT_CHECK(packed.len >= (int) sizeof(hdr));
	memcpy(&hdr, packed.data, sizeof(hdr));
	SIFT_CHECK(hdr.magic == SIFT_SCOPE_CTREE_MAGIC && hdr.version == SIFT_SCOPE_CTREE_VER && hdr.nchunks == 1);
	pfree(raw.data);
	pfree(packed.data);
}

int
main(void)
{
	check_chunk_planes_and_pack();
	return sift_check_summary();
}
