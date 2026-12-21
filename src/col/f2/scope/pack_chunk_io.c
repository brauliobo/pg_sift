#include "postgres.h"

#include "col/f2/scope/chunk_tree.h"
#include "col/f2/store/store.h"
#include "core/f2/meta.h"
#include "core/page_io.h"

void
sift_scope_align_chunk_out(SiftScopeWrite *out, uint32 len)
{
	static const char zeros[SIFT_PAGE_PAYLOAD] = {0};
	uint64		next = SIFT_PAYLOAD_BYTES(SIFT_PAYLOAD_PAGE(out->len) + 1);

	if (out->mark == NULL && SIFT_PAYLOAD_PAGES(len) == 1 && SIFT_PAYLOAD_PAGE(out->len + len - 1) != SIFT_PAYLOAD_PAGE(out->len))
		sift_scope_write(out, zeros, next - out->len);
}

uint64
sift_scope_copy_reused_chunk(SiftScopeWrite *out, ScopeChunkReader *old, uint64 old_off, uint32 old_len, bool align_page)
{
	uint64		off;

	if (out->reference_reused && (old_off & SIFT_SCOPE_EXTENT_BIT))
		return old_off;
	if (out->mark_reused != NULL && old != NULL && old->cow != NULL &&
		out->mark_reused(out->arg, old_off, old_len, SEC_SCOPE_COW_CHUNK))
	{
		off = out->len; out->len += old_len;
		return off;
	}
#ifdef SIFT_TESTING
	sift_f2_scope_chunk_stats.reused_bytes_written += old_len;
	sift_f2_scope_chunk_stats.clean_payload_bytes_reencoded += old_len;
#endif
	if (align_page && old_len <= SIFT_PAGE_PAYLOAD)
	{
		char	   *buf = palloc(old_len);

		sift_scope_ctree_packed_read(old, old_off, old_len, buf);
		sift_scope_align_chunk_out(out, old_len);
		sift_scope_write(out, buf, old_len);
		off = out->len - old_len;
		pfree(buf);
	}
	else
	{
		char	   *buf = palloc(SIFT_SCOPE_CHUNK_BYTES);
		uint32		at = 0;

		off = out->len;
		while (at < old_len)
		{
			uint32		n = Min(SIFT_SCOPE_CHUNK_BYTES, old_len - at);

			sift_scope_ctree_packed_read(old, old_off + at, n, buf);
			sift_scope_write(out, buf, n);
			at += n;
		}
		pfree(buf);
	}
	if (out->mark != NULL && old_len > 0)
		out->mark(out->arg, off, old_len, SEC_SCOPE_COW_CHUNK);
	return off;
}
