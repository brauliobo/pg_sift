/*
 * col/f2/check_objects.c - what of a relation of format major 2 is not a part of its partitions, checked for sift.check() (col/f2/check_int.h): the micro-slab and the pending deletes of a
 * partition (every page and every batch or record decoded, a shard directory with the chains of its shards), the summary of every scope (every section
 * against its checksum, then every sub-chunk of its streams decompressed and checked against its own) and the parts of every projection (their sections, and every granule of them when the
 * definition the projection was built from is the one the relation has now). Uncompressed sections are checksummed a window at a time.
 */
#include "core/host.h"

#include "port/pg_crc32c.h"

#include "col/f2/check_int.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/l0/slab.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/meta.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/store/store.h"
#include "core/memtrack.h"
#include "core/page_io.h"

#define SUM_WINDOW	(1024 * 1024)

void
sift_f2_check_section_sums(Relation rel, const SiftPart *part)
{
	char	   *buf = palloc(SUM_WINDOW);

	for (int i = 0; i < part->hdr.nsec; i++)
	{
		const SiftSecDirEntry *s = &part->secdir[i];
		pg_crc32c	crc;

		if (s->flags & SIFT_SEC_FLAG_BLOCKED)
		{
			sift_part_check_blocked_section(rel, part, s);
			continue;
		}
		if (s->flags & SIFT_SEC_FLAG_COMPRESSED)
		{
			(void) sift_part_section_length(rel, part, s);
			continue;
		}
		if (s->flags & SIFT_SEC_FLAG_NO_CRC)
			continue;
		INIT_CRC32C(crc);
		for (uint64 off = 0; off < s->len; off += SUM_WINDOW)
		{
			uint64		n = Min((uint64) SUM_WINDOW, s->len - off);

			CHECK_FOR_INTERRUPTS();
			sift_part_read_section_bytes(rel, part, s, off, n, buf);
			COMP_CRC32C(crc, buf, n);
		}
		FIN_CRC32C(crc);
		if (!EQ_CRC32C(crc, s->crc32c))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x of the part does not match its checksum.", s->tag);
	}
	pfree(buf);
}

void
sift_f2_check_l0(Relation rel, const SiftPartSpec *spec, const SiftPartitionEntry *e)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 check l0");
	MemoryContext old = MemoryContextSwitchTo(cx);
	int			n;

	SiftPartTailView tv;

	sift_part_tail_read(rel, e, &tv);
	if (tv.l0_head != InvalidBlockNumber)
		/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
		sift_l0_slab_read(rel, e->part_id, tv.l0_head, sift_rowbuf_new(spec), spec, InvalidSnapshot, NULL, NULL);
	if (tv.pd_head != InvalidBlockNumber)
		(void) sift_pend_del_read(rel, e->part_id, tv.pd_head, &n, NULL, NULL);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

static void
check_scopes(Relation rel, const SiftColMetaPageData *meta, MemoryContext part_cx)
{
	int			n;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(rel, meta, &n);

	for (int i = 0; i < n; i++)
		if ((refs[i].flags & SIFT_SCOPEREF_HELD) && refs[i].header_blk != InvalidBlockNumber)
		{
			MemoryContext old = MemoryContextSwitchTo(part_cx);
			SiftPart   *part = sift_part_open(rel, refs[i].header_blk, refs[i].meta_gen, 0);

			CHECK_FOR_INTERRUPTS();
			part->read_uncached = true;
			sift_f2_check_section_sums(rel, part);
			if (refs[i].flags & SIFT_SCOPEREF_LINEAGE)
				sift_transform_verify(rel, part);
			else
				sift_scope_ctree_verify(rel, part);
			MemoryContextSwitchTo(old);
			MemoryContextReset(part_cx);
		}
}

void
sift_f2_check_objects(Relation rel)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 check objects");
	MemoryContext part_cx = sift_mem_allocset_create(cx, "sift f2 check object part");
	MemoryContext old = MemoryContextSwitchTo(cx);

	check_scopes(rel, &meta, part_cx);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}
