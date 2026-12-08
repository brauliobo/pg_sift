/*
 * col/f2/check_objects.c - what of a relation of format major 2 is not a part of its partitions, checked for sift.check() (col/f2/check_int.h): the micro-slab and the pending deletes of a
 * partition (every page and every batch or record decoded, a shard directory with the chains of its shards), the summary of every scope (every section
 * against its checksum, then every sub-chunk of its streams decompressed and checked against its own) and the parts of every projection (their sections, and every granule of them when the
 * definition the projection was built from is the one the relation has now). The checksum of a section is read a window at a time, so that a section of any size costs one window.
 */
#include "core/host.h"

#include "port/pg_crc32c.h"

#include "col/f2/check_int.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/l0/slab.h"
#include "col/f2/meta.h"
#include "col/f2/proj/proj.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/store/store.h"
#include "core/f2/proj.h"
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

	if (e->l0_slab_blk != InvalidBlockNumber)
		/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
		sift_l0_slab_read(rel, e->part_id, e->l0_slab_blk, sift_rowbuf_new(spec), spec, InvalidSnapshot, NULL, NULL);
	if (e->pend_del_blk != InvalidBlockNumber)
		(void) sift_pend_del_read(rel, e->part_id, e->pend_del_blk, &n, NULL, NULL);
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
			sift_scope_ctree_verify(rel, part);
			MemoryContextSwitchTo(old);
			MemoryContextReset(part_cx);
		}
}

/* The definition a projection was built from, when the relation still has it */
static const SiftProjDef *
proj_def(const SiftManifestProjRef *ref, const SiftProjDef *defs, int ndefs)
{
	for (int i = 0; i < ndefs; i++)
		if (defs[i].spec_ok && defs[i].hash == ref->spec_hash && strcmp(defs[i].name, ref->name) == 0)
			return &defs[i];
	return NULL;
}

static void
check_projection(Relation rel, const SiftF2Store *store, const SiftProjColumns *cols, const SiftManifestProjRef *ref, const SiftProjDef *def,
				 MemoryContext part_cx)
{
	SiftProjParts parts = sift_manifest_read_proj_parts(rel, ref);
	SiftPartitionEntry whole = {.part_id = SIFT_PROJ_PART_ID};
	SiftProjPartSpec pps;
	uint64		granules = 0,
				rows = 0;

	if (def != NULL)
		sift_proj_part_spec(store, &def->spec, cols, &pps);
	for (int k = 0; k < parts.nparts; k++)
	{
		MemoryContext old = MemoryContextSwitchTo(part_cx);

		CHECK_FOR_INTERRUPTS();
		if (def != NULL)
			sift_f2_check_part(rel, &pps.spec, &whole, &parts.parts[k], &granules, &rows);
		else
		{
			SiftPart *part = sift_part_open_desc(rel, &parts.parts[k], SIFT_PROJ_PART_ID);

			part->read_uncached = true;
			sift_f2_check_section_sums(rel, part);
		}
		MemoryContextSwitchTo(old);
		MemoryContextReset(part_cx);
	}
}

static void
check_projections(Relation rel, const SiftColMetaPageData *meta, MemoryContext part_cx)
{
	SiftF2Store *store;
	SiftProjColumns cols;
	SiftProjDef *defs;
	SiftManifestProjRef *refs;
	int			ndefs,
				nrefs;

	if (meta->nprojs == 0)
		return;
	store = sift_f2_store_open(rel);
	cols = sift_proj_columns_of_store(rel, store);
	defs = sift_proj_defs_load(rel, &cols, &ndefs);
	refs = sift_manifest_read_projs(rel, meta, &nrefs);
	for (int i = 0; i < nrefs; i++)
		check_projection(rel, store, &cols, &refs[i], refs[i].state == SIFT_PROJ_READY ? proj_def(&refs[i], defs, ndefs) : NULL, part_cx);
}

void
sift_f2_check_objects(Relation rel)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 check objects");
	MemoryContext part_cx = sift_mem_allocset_create(cx, "sift f2 check object part");
	MemoryContext old = MemoryContextSwitchTo(cx);

	check_scopes(rel, &meta, part_cx);
	check_projections(rel, &meta, part_cx);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}
