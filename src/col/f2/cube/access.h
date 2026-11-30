#ifndef SIFT_COL_SCOPE_ACCESS_H
#define SIFT_COL_SCOPE_ACCESS_H

#define SIFT_SCOPE_KEY_BLOCK		256

/* SEC_SCOPE_TOPK: legacy LZ4 has a uint32 raw length, while the blocks end with a fence per key block and a final end fence. */
#define SIFT_SEC_LZ4				(1U << 0)
#define SIFT_SEC_TOPK_BLOCKS		(1U << 1)
#define SIFT_SCOPE_TOPK_LZ4_MIN_PCT	10

typedef struct SiftScopeTopKBlock
{
	uint32		raw_off;
	uint32		stored_off;
} SiftScopeTopKBlock;

static inline bool
sift_scope_inner_lz4(void)
{
	return sift_colz_available(SIFT_CC_ALG_LZ4) && !sift_colz_available(SIFT_CC_ALG_ZSTD);
}

static inline bool
sift_scope_bytes_fit(const SiftScopeSection *s, uint64 off, uint64 len)
{
	return off <= s->len && len <= s->len - off;
}

static inline void
sift_scope_bytes_read(const SiftScopeSection *s, uint64 off, uint64 len, void *dst)
{
	SIFT_INVARIANT(sift_scope_bytes_fit(s, off, len), "scope object: byte range outside section");
	if (s->p != NULL)
		memcpy(dst, s->p + off, len);
	else if (len != 0)
		s->read(s->arg, s->off + off, len, dst);
}

static inline const char *
sift_scope_bytes_view(const SiftScopeSection *s, uint64 off, uint64 len, char **owned)
{
	SIFT_INVARIANT(sift_scope_bytes_fit(s, off, len), "scope object: byte range outside section");
	*owned = NULL;
	if (s->p != NULL)
		return s->p + off;
	*owned = palloc(Max(len, 1));
	sift_scope_bytes_read(s, off, len, *owned);
	return *owned;
}

static inline void
sift_scope_bytes_append(StringInfo out, const SiftScopeSection *s, uint64 off, uint32 len)
{
	enlargeStringInfo(out, len);
	sift_scope_bytes_read(s, off, len, out->data + out->len);
	out->len += len;
	out->data[out->len] = '\0';
}

static inline const SiftScopePartMapEntry *
sift_scope_part_at(const SiftScopeMeta *m, uint32 i, SiftScopePartMapEntry *out)
{
	if (m->parts != NULL)
		return &m->parts[i];
	sift_scope_bytes_read(&m->partmap, (uint64) i * sizeof(*out), sizeof(*out), out);
	return out;
}

static inline const SiftScopeL0SliceEntry *
sift_scope_slice_at(const SiftScopeMeta *m, uint32 i, SiftScopeL0SliceEntry *out)
{
	if (m->slices != NULL)
		return &m->slices[i];
	sift_scope_bytes_read(&m->l0, m->slices_off + (uint64) i * sizeof(*out), sizeof(*out), out);
	return out;
}

static inline const SiftScopeL1Node *
sift_scope_node_at(const SiftScopeMeta *m, uint32 i, SiftScopeL1Node *out)
{
	if (m->nodes != NULL)
		return &m->nodes[i];
	sift_scope_bytes_read(&m->l1, m->nodes_off + (uint64) i * sizeof(*out), sizeof(*out), out);
	return out;
}

static inline const SiftScopeL2Root *
sift_scope_root_at(const SiftScopeMeta *m, uint32 i, SiftScopeL2Root *out)
{
	if (m->roots != NULL)
		return &m->roots[i];
	sift_scope_bytes_read(&m->l2, m->roots_off + (uint64) i * sizeof(*out), sizeof(*out), out);
	return out;
}

#endif
