/* check-memory: allow-allocs folded correction capture is bounded by SIFT_TRANSFORM_CORR_CAP */
/*
 * col/f2/compact/corr_row.c - Format 2.4 folded delete/update row-delta capture.
 */
#include "core/host.h"
#include "core/memtrack.h"
#include "col/f2/compact/corr_row.h"
#include "col/f2/meta.h"

struct SiftCorrSnap
{
	int			n;
	int			ncols;
	SiftCellKind *kinds;
	int16	   *parent;
	uint32	  **estart;
	int64	  **i;
	double	  **f;
	char	 ***s;
	uint32	  **slen;
	bool	  **isnull;
	MemoryContext cx;
};

static inline bool
corr_kind_supported(SiftCellKind k)
{
	return k == SIFT_CELL_INT || k == SIFT_CELL_F8 || k == SIFT_CELL_STR;
}

static bool
sift_corr_row_enabled(Relation rel)
{
	SiftColMetaPageData meta;

	if (rel == NULL)
		return false;
	meta = sift_col_meta_read(rel);
	return (meta.common.compat_flags & SIFT_F24_LOGICAL_LINEAGE) != 0 &&
		sift_transform_has_preagg(rel);
}

void
sift_corr_row_init(SiftCorrRowBuf *buf, Relation rel, MemoryContext cx)
{
	memset(buf, 0, sizeof(*buf));
	buf->cx = cx != NULL ? cx : CurrentMemoryContext;
	buf->enabled = sift_corr_row_enabled(rel);
}

static bool
reserve_corr(SiftCorrRowBuf *buf, uint32 extra_payload)
{
	MemoryContext old;

	if (buf->overflow)
		return false;
	if ((uint64) buf->payload_len + extra_payload > SIFT_TRANSFORM_CORR_CAP ||
		(uint64) (buf->ncorrs + 1) * sizeof(SiftTransformCorrection) > SIFT_TRANSFORM_CORR_CAP)
	{
		buf->overflow = true;
		return false;
	}
	old = MemoryContextSwitchTo(buf->cx);
	if (buf->ncorrs == buf->corr_cap)
	{
		uint32		ncap = buf->corr_cap > 0 ? buf->corr_cap * 2 : 32;

		buf->corrs = buf->corrs != NULL
			? repalloc_array(buf->corrs, SiftTransformCorrection, ncap)
			: palloc_array(SiftTransformCorrection, ncap);
		buf->corr_cap = ncap;
	}
	if (buf->payload_len + extra_payload > buf->payload_cap)
	{
		uint32		ncap = buf->payload_cap > 0 ? buf->payload_cap * 2 : 1024;

		while (ncap < buf->payload_len + extra_payload)
			ncap *= 2;
		ncap = Min(ncap, SIFT_TRANSFORM_CORR_CAP);
		buf->payload = buf->payload != NULL
			? repalloc(buf->payload, ncap)
			: palloc(ncap);
		buf->payload_cap = ncap;
	}
	MemoryContextSwitchTo(old);
	return true;
}

typedef struct CorrColSrc
{
	int			ncols;
	const SiftCellKind *kinds;
	const int16 *parent;
	uint32	  **estart;
	bool	  **isnull;
	int64	  **i;
	double	  **f;
	const char ***s;
	uint32	  **slen;
} CorrColSrc;

static inline bool
corr_src_is_child(const CorrColSrc *src, int c)
{
	return src->parent != NULL && src->parent[c] >= 0;
}

static inline void
corr_src_child_range(const CorrColSrc *src, int c, uint32 r, uint32 *e0, uint32 *e1)
{
	const int16 g = src->parent[c];

	*e0 = src->estart[g][r];
	*e1 = src->estart[g][r + 1];
}

static inline bool
corr_src_is_group(const CorrColSrc *src, int c)
{
	return src->estart != NULL && src->estart[c] != NULL;
}

static inline bool
corr_src_skip(const CorrColSrc *src, int c)
{
	if (src->isnull[c] == NULL)
		return true;
	return !corr_kind_supported(src->kinds[c]);
}

static void
emit_val_at(const CorrColSrc *src, int c, uint32 idx, uint8 base_flags,
			SiftCorrVal *out, uint8 *strs, uint32 *soff)
{
	SiftCorrVal v = {.leaf = (uint16) c, .kind = (uint8) src->kinds[c]};

	v.isnull = base_flags | (src->isnull[c][idx] ? SIFT_CORR_VAL_NULL : 0);
	if (!src->isnull[c][idx])
	{
		if (src->kinds[c] == SIFT_CELL_F8)
			memcpy(&v.val, &src->f[c][idx], sizeof(double));
		else if (src->kinds[c] == SIFT_CELL_STR)
		{
			uint32		len = src->slen[c][idx];

			v.str_len = len;
			v.val = (int64) *soff;
			if (len > 0)
				memcpy(strs + *soff, src->s[c][idx], len);
			*soff += len;
		}
		else
			v.val = src->i[c][idx];
	}
	*out = v;
}

static void
emit_row_common(SiftCorrRowBuf *buf, const CorrColSrc *src, int r,
				uint64 src_gen, uint32 granule, uint16 kind, uint16 flags)
{
	uint32		nvals32 = 0;
	uint16		nvals;
	uint16		hdr_flags = 0;
	uint32		str_bytes = 0;
	uint32		total;
	uint32		stride;
	uint32		off;
	SiftCorrRowHdr hdr;
	SiftCorrVal *vals;
	uint8	   *strs;
	uint32		soff = 0;
	uint16		vi = 0;

	if (buf == NULL || !buf->enabled || buf->overflow)
		return;
	for (int c = 0; c < src->ncols; c++)
	{
		if (corr_src_is_group(src, c))
		{
			hdr_flags |= SIFT_CORR_ROW_F_HAS_ELEMS;
			nvals32++;
			continue;
		}
		if (corr_src_skip(src, c))
			continue;
		if (corr_src_is_child(src, c))
		{
			uint32		e0, e1;

			corr_src_child_range(src, c, (uint32) r, &e0, &e1);
			hdr_flags |= SIFT_CORR_ROW_F_HAS_ELEMS;
			nvals32 += e1 - e0;
			if (src->kinds[c] == SIFT_CELL_STR)
				for (uint32 e = e0; e < e1; e++)
					if (!src->isnull[c][e])
						str_bytes += src->slen[c][e];
			continue;
		}
		nvals32++;
		if (src->kinds[c] == SIFT_CELL_STR && !src->isnull[c][r])
			str_bytes += src->slen[c][r];
	}
	if (nvals32 > PG_UINT16_MAX)
	{
		buf->overflow = true;
		return;
	}
	nvals = (uint16) nvals32;
	total = (uint32) sizeof(SiftCorrRowHdr) + (uint32) nvals * (uint32) sizeof(SiftCorrVal) + str_bytes;
	stride = sift_transform_corr_payload_stride(total);
	if (!reserve_corr(buf, stride))
		return;
	off = buf->payload_len;
	memset(buf->payload + off + total, 0, stride - total);
	hdr = (SiftCorrRowHdr) {.nvals = nvals, .flags = hdr_flags, .str_bytes = str_bytes};
	memcpy(buf->payload + off, &hdr, sizeof(hdr));
	vals = (SiftCorrVal *) (buf->payload + off + sizeof(hdr));
	strs = buf->payload + off + sizeof(hdr) + (uint32) nvals * (uint32) sizeof(SiftCorrVal);
	for (int c = 0; c < src->ncols; c++)
	{
		if (corr_src_is_group(src, c))
		{
			uint32		cnt = src->estart[c][r + 1] - src->estart[c][r];
			SiftCorrVal v = {
				.leaf = (uint16) c,
				.kind = (uint8) src->kinds[c],
				.isnull = SIFT_CORR_VAL_GROUP | ((src->isnull[c] != NULL && src->isnull[c][r]) ? SIFT_CORR_VAL_NULL : 0),
				.str_len = 0,
				.val = (int64) cnt
			};

			vals[vi++] = v;
			continue;
		}
		if (corr_src_skip(src, c))
			continue;
		if (corr_src_is_child(src, c))
		{
			uint32		e0, e1;

			corr_src_child_range(src, c, (uint32) r, &e0, &e1);
			for (uint32 e = e0; e < e1; e++)
				emit_val_at(src, c, e, SIFT_CORR_VAL_CHILD, &vals[vi++], strs, &soff);
			continue;
		}
		emit_val_at(src, c, (uint32) r, 0, &vals[vi++], strs, &soff);
	}
	buf->payload_len += stride;
	buf->corrs[buf->ncorrs++] = (SiftTransformCorrection) {
		.consumer_identity = 0,
		.source_gen = src_gen,
		.src_granule = granule,
		.dst_idx = 0,
		.dst_granule = 0,
		.kind = kind,
		.flags = flags,
		.payload_off = off,
		.payload_len = total
	};
}

static void
emit_row_from_rb(SiftCorrRowBuf *buf, const SiftRowBuf *rb, int r,
				 uint64 src_gen, uint32 granule, uint16 kind, uint16 flags)
{
	CorrColSrc	src = {rb->ncols, rb->kinds, rb->parent, rb->estart, rb->isnull, rb->i, rb->f, rb->s, rb->slen};

	emit_row_common(buf, &src, r, src_gen, granule, kind, flags);
}

static void
emit_row_from_snap(SiftCorrRowBuf *buf, const SiftCorrSnap *snap, int r,
				   uint64 src_gen, uint32 granule, uint16 kind, uint16 flags)
{
	CorrColSrc	src = {snap->ncols, snap->kinds, snap->parent, snap->estart, snap->isnull, snap->i, snap->f, (const char ***) snap->s, snap->slen};

	emit_row_common(buf, &src, r, src_gen, granule, kind, flags);
}

void
sift_corr_row_capture_dead(SiftCorrRowBuf *buf, const SiftRowBuf *one,
						   uint64 src_gen, uint32 granule, uint32 r0, DeadBits dead)
{
	if (buf == NULL || !buf->enabled || buf->overflow || dead == NULL || one == NULL)
		return;
	for (int r = 0; r < one->n; r++)
		if (sift_compact_bits_dead(dead, granule, (uint16) (r0 + r)))
			emit_row_from_rb(buf, one, r, src_gen, granule,
							 SIFT_XFORM_CORR_PREAGG_SUB, SIFT_XFORM_CORR_F_DV);
}

SiftCorrSnap *
sift_corr_row_snapshot_before_fold(const SiftCorrRowBuf *buf, const SiftRowBuf *one,
								   uint64 src_gen, uint32 granule, void *fold)
{
	MemoryContext cx;
	MemoryContext old;
	SiftCorrSnap *snap;

	if (buf == NULL || !buf->enabled || buf->overflow || one == NULL || one->n == 0 ||
		(fold != NULL && (sift_compact_fold == NULL || !sift_compact_fold->folds_granule(fold, src_gen, granule))))
		return NULL;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift corr snap");
	old = MemoryContextSwitchTo(cx);
	snap = palloc0_object(SiftCorrSnap);
	snap->cx = cx;
	snap->n = one->n;
	snap->ncols = one->ncols;
	snap->kinds = palloc_array(SiftCellKind, one->ncols);
	memcpy(snap->kinds, one->kinds, (Size) one->ncols * sizeof(SiftCellKind));
	if (one->parent != NULL)
	{
		snap->parent = palloc_array(int16, one->ncols);
		memcpy(snap->parent, one->parent, (Size) one->ncols * sizeof(int16));
	}
	if (one->estart != NULL)
	{
		snap->estart = palloc0_array(uint32 *, one->ncols);
		for (int c = 0; c < one->ncols; c++)
			if (one->estart[c] != NULL)
			{
				snap->estart[c] = palloc_array(uint32, (Size) one->n + 1);
				memcpy(snap->estart[c], one->estart[c], ((Size) one->n + 1) * sizeof(uint32));
			}
	}
	snap->i = palloc0_array(int64 *, one->ncols);
	snap->f = palloc0_array(double *, one->ncols);
	snap->s = palloc0_array(char **, one->ncols);
	snap->slen = palloc0_array(uint32 *, one->ncols);
	snap->isnull = palloc0_array(bool *, one->ncols);
	for (int c = 0; c < one->ncols; c++)
	{
		bool		is_group = sift_rowbuf_is_group(one, c);
		bool		is_child = sift_rowbuf_is_child(one, c);
		uint32		cnt;

		if (is_group)
		{
			if (one->isnull[c] != NULL)
			{
				snap->isnull[c] = palloc_array(bool, one->n);
				memcpy(snap->isnull[c], one->isnull[c], (Size) one->n * sizeof(bool));
			}
			continue;
		}
		if (!corr_kind_supported(one->kinds[c]))
			continue;
		cnt = is_child ? one->nelem[one->parent[c]] : (uint32) one->n;
		if (cnt == 0)
			continue;
		snap->isnull[c] = palloc_array(bool, cnt);
		memcpy(snap->isnull[c], one->isnull[c], (Size) cnt * sizeof(bool));
		if (one->kinds[c] == SIFT_CELL_F8)
		{
			snap->f[c] = palloc_array(double, cnt);
			memcpy(snap->f[c], one->f[c], (Size) cnt * sizeof(double));
		}
		else if (one->kinds[c] == SIFT_CELL_STR)
		{
			snap->s[c] = palloc0_array(char *, cnt);
			snap->slen[c] = palloc_array(uint32, cnt);
			memcpy(snap->slen[c], one->slen[c], (Size) cnt * sizeof(uint32));
			for (uint32 r = 0; r < cnt; r++)
				if (!one->isnull[c][r] && one->slen[c][r] > 0)
				{
					snap->s[c][r] = palloc(one->slen[c][r]);
					memcpy(snap->s[c][r], one->s[c][r], one->slen[c][r]);
				}
		}
		else
		{
			snap->i[c] = palloc_array(int64, cnt);
			memcpy(snap->i[c], one->i[c], (Size) cnt * sizeof(int64));
		}
	}
	MemoryContextSwitchTo(old);
	return snap;
}

static bool
val_changed(const SiftCorrSnap *snap, const SiftRowBuf *after, int c, uint32 ia, uint32 ib)
{
	if (snap->isnull[c][ia] != after->isnull[c][ib])
		return true;
	if (snap->isnull[c][ia])
		return false;
	if (snap->kinds[c] == SIFT_CELL_F8)
	{
		uint64		a, b;

		memcpy(&a, &snap->f[c][ia], sizeof(double));
		memcpy(&b, &after->f[c][ib], sizeof(double));
		return a != b;
	}
	if (snap->kinds[c] == SIFT_CELL_STR)
	{
		if (snap->slen[c][ia] != after->slen[c][ib])
			return true;
		return snap->slen[c][ia] > 0 && memcmp(snap->s[c][ia], after->s[c][ib], snap->slen[c][ia]) != 0;
	}
	return snap->i[c][ia] != after->i[c][ib];
}

static bool
row_changed(const SiftCorrSnap *snap, const SiftRowBuf *after, int r)
{
	for (int c = 0; c < snap->ncols; c++)
	{
		if (snap->estart != NULL && snap->estart[c] != NULL)
		{
			uint32		cn_a = snap->estart[c][r + 1] - snap->estart[c][r];
			uint32		cn_b = (after->estart != NULL && after->estart[c] != NULL) ?
				(after->estart[c][r + 1] - after->estart[c][r]) : 0;

			if (cn_a != cn_b)
				return true;
			if (snap->isnull[c] != NULL && after->isnull[c] != NULL &&
				snap->isnull[c][r] != after->isnull[c][r])
				return true;
			continue;
		}
		if (snap->isnull[c] == NULL)
			continue;
		if (snap->parent != NULL && snap->parent[c] >= 0)
		{
			int16		g = snap->parent[c];
			uint32		a0 = snap->estart[g][r];
			uint32		a1 = snap->estart[g][r + 1];
			uint32		b0 = after->estart[g][r];

			for (uint32 k = 0; k < a1 - a0; k++)
				if (val_changed(snap, after, c, a0 + k, b0 + k))
					return true;
			continue;
		}
		if (val_changed(snap, after, c, (uint32) r, (uint32) r))
			return true;
	}
	return false;
}

void
sift_corr_row_diff_after_fold(SiftCorrRowBuf *buf, SiftCorrSnap *snap, const SiftRowBuf *after,
							  uint64 src_gen, uint32 granule, uint32 r0, DeadBits dead)
{
	if (snap == NULL)
		return;
	if (buf != NULL && buf->enabled && !buf->overflow && after != NULL && after->n == snap->n)
	{
		for (int r = 0; r < snap->n; r++)
		{
			if (dead != NULL && sift_compact_bits_dead(dead, granule, (uint16) (r0 + r)))
				continue;
			if (!row_changed(snap, after, r))
				continue;
			emit_row_from_snap(buf, snap, r, src_gen, granule,
							   SIFT_XFORM_CORR_PREAGG_SUB, SIFT_XFORM_CORR_F_CD);
			emit_row_from_rb(buf, after, r, src_gen, granule,
							 SIFT_XFORM_CORR_PREAGG_ADD, SIFT_XFORM_CORR_F_CD);
		}
	}
	MemoryContextDelete(snap->cx);
}

void
sift_corr_row_attach_draft(SiftTransformDraft *d, const SiftCorrRowBuf *buf)
{
	uint32		old_nc, old_pb, new_nc, new_pb;

	if (d == NULL || buf == NULL || !buf->enabled)
		return;
	if (buf->overflow)
	{
		d->fold_overflow = true;
		d->flags &= ~SIFT_XFORM_F_COMPLETE_CORR;
		return;
	}
	if (buf->ncorrs == 0)
		return;
	old_nc = d->ncorrections;
	old_pb = d->corr_payload_bytes;
	new_nc = old_nc + buf->ncorrs;
	new_pb = old_pb + buf->payload_len;
	d->corrs = d->corrs != NULL
		? repalloc_array(d->corrs, SiftTransformCorrection, new_nc)
		: palloc_array(SiftTransformCorrection, new_nc);
	d->corr_payload = d->corr_payload != NULL
		? repalloc(d->corr_payload, Max(new_pb, 1U))
		: palloc(Max(new_pb, 1U));
	if (buf->payload_len > 0)
		memcpy(d->corr_payload + old_pb, buf->payload, buf->payload_len);
	for (uint32 i = 0; i < buf->ncorrs; i++)
	{
		SiftTransformCorrection c = buf->corrs[i];

		c.payload_off += old_pb;
		d->corrs[old_nc + i] = c;
	}
	d->ncorrections = new_nc;
	d->corr_payload_bytes = new_pb;
	if (!d->fold_overflow)
		d->flags |= SIFT_XFORM_F_COMPLETE_CORR;
}
