/*
 * col/f2/scope/chunk_tree_verify.c - Full-stream integrity verification for chunked/page-tree scope_meta.
 */
#include "postgres.h"

#include "col/f2/cube/opt_stream.h"
#include "col/f2/scope/chunk_cow.h"
#include "core/f2/meta.h"
#include "core/page_io.h"

void
sift_scope_ctree_verify(Relation rel, const SiftPart *part)
{
	SiftScopeMeta m = {0};
	ScopeChunkReader *r;
	char	   *buf;

	if (!sift_f2_scope_open_part(rel, part, &m, 0))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The scope summary does not open.");
	r = m.chunk_reader;
	r->verify = true;
	r->hot_hdr_raw = NULL;
	for (uint32 s = 0; s < r->nlru; s++)
		r->lru[s].used = 0;
	for (uint32 s = 0; s < lengthof(r->opt_cache); s++)
		r->opt_cache[s].checked = false;
	buf = palloc(SIFT_SCOPE_CHUNK_BYTES);
	for (uint64 off = 0; off < r->rawlen; off += SIFT_SCOPE_CHUNK_BYTES)
	{
		CHECK_FOR_INTERRUPTS();
		sift_ctree_read(r, off, Min((uint64) SIFT_SCOPE_CHUNK_BYTES, r->rawlen - off), buf);
	}
	pfree(buf);
	if (!sift_opt_stream_verify(&m.dset_streams, SIFT_OPT_STREAM_MAGIC_DSET) ||
		!sift_opt_stream_verify(&m.lazy_groups, SIFT_OPT_STREAM_MAGIC_GROUP))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Invalid scope optional stream directory.");
	sift_scope_meta_close(&m);
}
