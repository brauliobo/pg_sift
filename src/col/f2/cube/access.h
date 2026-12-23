#ifndef SIFT_COL_SCOPE_ACCESS_H
#define SIFT_COL_SCOPE_ACCESS_H

#include "core/damage.h"

/* The records of a dim or a rollup: nk keys, row count, GroupM[nmeas], GroupExt[nmeas] when minmax, and GroupBins[nbins] when dim_bins */
static inline uint32
sift_shape_nbins(const SiftScopeShape *s)
{
	return (s->dim_bins && sift_mm_any(s->bin_meas)) ? sift_mm_popcount(s->bin_meas) : 0;
}

static inline uint32
sift_shape_bin_ord(const SiftScopeShape *s, int m)
{
	return sift_mm_popcount_below(s->bin_meas, (uint32) m);
}

static inline Size
sift_rec_size(const SiftScopeShape *s, uint32 nk)
{
	return (Size) (nk + 1) * sizeof(int64) +
		(Size) s->nmeas * (sizeof(SiftScopeGroupM) + (s->minmax ? sizeof(SiftScopeGroupExt) : 0)) +
		(Size) sift_shape_nbins(s) * sizeof(SiftScopeGroupBins);
}

static inline SiftScopeGroupBins *
sift_rec_bins(const SiftScopeShape *s, char *rec, uint32 nk)
{
	return (SiftScopeGroupBins *) (rec + (Size) (nk + 1) * sizeof(int64) +
		(Size) s->nmeas * (sizeof(SiftScopeGroupM) + (s->minmax ? sizeof(SiftScopeGroupExt) : 0)));
}

/* The fields of a record of a dim or a rollup with nk keys */
typedef struct SiftScopeRecView
{
	const int64 *keys;
	uint64		cnt;
	const SiftScopeGroupM *gm;
	const SiftScopeGroupExt *ge;	/* NULL without minmax */
	const SiftScopeGroupBins *gb;	/* NULL without dim_bins */
} SiftScopeRecView;

static inline SiftScopeRecView
sift_rec_view(const SiftScopeShape *s, const char *rec, uint32 nk)
{
	const SiftScopeGroupM *gm = (const SiftScopeGroupM *) (rec + (Size) (nk + 1) * sizeof(int64));

	return (SiftScopeRecView) {
		.keys = (const int64 *) rec,
		.cnt = *(const uint64 *) (rec + (Size) nk * sizeof(int64)),
		.gm = gm,
		.ge = s->minmax ? (const SiftScopeGroupExt *) ((const char *) gm + (Size) s->nmeas * sizeof(SiftScopeGroupM)) : NULL,
		.gb = s->dim_bins ? sift_rec_bins(s, (char *) rec, nk) : NULL,
	};
}

#define SIFT_SCOPE_KEY_BLOCK		256

/* SEC_SCOPE_TOPK: legacy LZ4 has a uint32 raw length, while the blocks end with a fence per key block and a final end fence. */
#define SIFT_SEC_LZ4				(1U << 0)
#define SIFT_SEC_TOPK_BLOCKS		(1U << 1)
#define SIFT_SEC_TOPK_BLOCKS64	(1U << 2)
#define SIFT_SCOPE_TOPK_LZ4_MIN_PCT	10

typedef struct SiftScopeTopKBlock
{
	uint32		raw_off;
	uint32		stored_off;
} SiftScopeTopKBlock;

typedef struct SiftScopeTopKBlock64
{
	uint64		raw_off;
	uint64		stored_off;
} SiftScopeTopKBlock64;

typedef struct SiftScopeWrite
{
	void		(*append) (void *arg, const void *bytes, uint64 n);
	void	   *arg;
	uint64		len;
	void		(*read) (void *arg, uint64 off, uint64 n, void *dst);
	void		(*write_at) (void *arg, uint64 off, const void *bytes, uint64 n);
	void		(*mark) (void *arg, uint64 off, uint64 len, uint16 tag);
	bool		(*mark_reused) (void *arg, uint64 old_off, uint64 len, uint16 tag);
	bool		reference_reused;
	bool		(*borrow) (void *arg, const SiftScopeSection *section, uint64 off, uint64 len);
	const void *borrow_source;
	bool		(*stop) (void);
} SiftScopeWrite;

static inline void
sift_scope_write(SiftScopeWrite *out, const void *bytes, uint64 n)
{
	if (n != 0)
		out->append(out->arg, bytes, n);
	out->len += n;
}

static inline void
sift_scope_write_pad(SiftScopeWrite *out)
{
	const uint64 zero = 0;

	sift_scope_write(out, &zero, (8 - (out->len & 7)) & 7);
}

static inline uint64
sift_scope_ring_offset(const SiftScopeL2Root *root)
{
	return ((uint64) root->reserved0 << 32) | root->topk_off;
}

static inline uint64
sift_scope_monthmap_offset(const SiftScopeMeta *m, const SiftScopeL2Root *r)
{
	return (m->hdr.flags & SIFT_SMETA_OFF64)
		? (((uint64) ((uint32) r->reserved1[1]) << 32) | r->monthmap_off)
		: (uint64) r->monthmap_off;
}

/* 64-bit Layer B offset helpers (object.c / inline) */
extern uint64 sift_scope_l0_cube_off(const SiftScopeMeta *m, uint32 slice_id, const SiftScopeL0SliceEntry *slice);
extern uint64 sift_scope_l1_base(const SiftScopeMeta *m, const SiftScopeL1Node *n);

static inline uint64
sift_scope_l2_base(const SiftScopeL2Root *r)
{
	if ((r->flags & SIFT_L2_REL_OFF) != 0)
		return ((r->reserved1[1] >> 32) << 32) | r->all_cube_off;
	return (uint64) r->all_cube_off;
}

static inline uint64
sift_scope_l2_month_dir_off(const SiftScopeL2Root *r)
{
	if ((r->flags & SIFT_L2_REL_OFF) != 0)
		return sift_scope_l2_base(r) + r->month_dir_off;
	return (uint64) r->month_dir_off;
}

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

/* A stored offset or length that points outside its section is damage of the scope object */
static inline void
sift_scope_bytes_check(const SiftScopeSection *s, uint64 off, uint64 len)
{
	if (unlikely(!sift_scope_bytes_fit(s, off, len)))
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: %llu bytes at %llu lie outside a section of %llu bytes",
									   (unsigned long long) len, (unsigned long long) off, (unsigned long long) s->len));
}

static inline void
sift_scope_bytes_read(const SiftScopeSection *s, uint64 off, uint64 len, void *dst)
{
	sift_scope_bytes_check(s, off, len);
	if (len == 0)
		return;
	if (s->p != NULL)
		memcpy(dst, s->p + off, len);
	else
		s->read(s->arg, s->off + off, len, dst);
}

static inline const char *
sift_scope_bytes_view(const SiftScopeSection *s, uint64 off, uint64 len, char **owned)
{
	sift_scope_bytes_check(s, off, len);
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

/* An entry of a table of the object is named by its index: one past the count the header gives is damage of the object */
static inline void
sift_scope_index_check(uint32 i, uint32 count)
{
	if (unlikely(i >= count))
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: entry %u of a table of %u", i, count));
}

extern void sift_v3_part_at(const SiftScopeMeta *m, uint32 i, SiftScopePartMapEntry *out);
extern uint32 sift_v3_part_phys_first_at(const SiftScopeMeta *m, uint32 i);

static inline const SiftScopePartMapEntry *
sift_scope_part_at(const SiftScopeMeta *m, uint32 i, SiftScopePartMapEntry *out)
{
	sift_scope_index_check(i, m->hdr.nparts);
	if (m->hdr.version == SIFT_SCOPE_META_VER_V3)
	{
		sift_v3_part_at(m, i, out);
		return out;
	}
	if (m->parts != NULL)
		return &m->parts[i];
	sift_scope_bytes_read(&m->partmap, (uint64) i * sizeof(*out), sizeof(*out), out);
	return out;
}

static inline const SiftScopeL0SliceEntry *
sift_scope_slice_at(const SiftScopeMeta *m, uint32 i, SiftScopeL0SliceEntry *out)
{
	sift_scope_index_check(i, m->hdr.nl0_slices);
	if (m->slices != NULL)
		return &m->slices[i];
	sift_scope_bytes_read(&m->l0, m->slices_off + (uint64) i * sizeof(*out), sizeof(*out), out);
	return out;
}

static inline const SiftScopeL1Node *
sift_scope_node_at(const SiftScopeMeta *m, uint32 i, SiftScopeL1Node *out)
{
	sift_scope_index_check(i, m->hdr.nl1_nodes);
	if (m->nodes != NULL)
		return &m->nodes[i];
	sift_scope_bytes_read(&m->l1, m->nodes_off + (uint64) i * sizeof(*out), sizeof(*out), out);
	return out;
}

static inline const SiftScopeL2Root *
sift_scope_root_at(const SiftScopeMeta *m, uint32 i, SiftScopeL2Root *out)
{
	sift_scope_index_check(i, m->hdr.nkeys);
	if (m->roots != NULL)
		return &m->roots[i];
	sift_scope_bytes_read(&m->l2, m->roots_off + (uint64) i * sizeof(*out), sizeof(*out), out);
	return out;
}

#endif
