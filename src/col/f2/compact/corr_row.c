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

bool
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

void
sift_corr_row_free(SiftCorrRowBuf *buf)
{
	if (buf == NULL)
		return;
	if (buf->corrs != NULL)
		pfree(buf->corrs);
	if (buf->payload != NULL)
		pfree(buf->payload);
	memset(buf, 0, sizeof(*buf));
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
		buf->payload = buf->payload != NULL
			? repalloc(buf->payload, ncap)
			: palloc(ncap);
		buf->payload_cap = ncap;
	}
	MemoryContextSwitchTo(old);
	return true;
}

static void
emit_row_from_rb(SiftCorrRowBuf *buf, const SiftRowBuf *rb, int r,
				 uint64 src_gen, uint32 granule, uint16 kind, uint16 flags)
{
	uint16		nvals = 0;
	uint32		str_bytes = 0;
	uint32		total;
	uint32		off;
	SiftCorrRowHdr hdr;
	SiftCorrVal *vals;
	uint8	   *strs;
	uint32		soff = 0;
	uint16		vi = 0;

	if (buf == NULL || !buf->enabled || buf->overflow)
		return;
	for (int c = 0; c < rb->ncols; c++)
	{
		if (sift_rowbuf_is_child(rb, c) || sift_rowbuf_is_group(rb, c) || !corr_kind_supported(rb->kinds[c]))
			continue;
		nvals++;
		if (rb->kinds[c] == SIFT_CELL_STR && !rb->isnull[c][r])
			str_bytes += rb->slen[c][r];
	}
	total = (uint32) sizeof(SiftCorrRowHdr) + (uint32) nvals * (uint32) sizeof(SiftCorrVal) + str_bytes;
	if (!reserve_corr(buf, total))
		return;
	off = buf->payload_len;
	hdr = (SiftCorrRowHdr) {.nvals = nvals, .flags = 0, .str_bytes = str_bytes};
	memcpy(buf->payload + off, &hdr, sizeof(hdr));
	vals = (SiftCorrVal *) (buf->payload + off + sizeof(hdr));
	strs = buf->payload + off + sizeof(hdr) + (uint32) nvals * (uint32) sizeof(SiftCorrVal);
	for (int c = 0; c < rb->ncols; c++)
	{
		SiftCorrVal v = {.leaf = (uint16) c, .kind = (uint8) rb->kinds[c]};

		if (sift_rowbuf_is_child(rb, c) || sift_rowbuf_is_group(rb, c) || !corr_kind_supported(rb->kinds[c]))
			continue;
		v.isnull = rb->isnull[c][r] ? 1 : 0;
		if (!v.isnull)
		{
			if (rb->kinds[c] == SIFT_CELL_F8)
				memcpy(&v.val, &rb->f[c][r], sizeof(double));
			else if (rb->kinds[c] == SIFT_CELL_STR)
			{
				uint32		len = rb->slen[c][r];

				v.str_len = len;
				v.val = (int64) soff;
				if (len > 0)
					memcpy(strs + soff, rb->s[c][r], len);
				soff += len;
			}
			else
				v.val = rb->i[c][r];
		}
		vals[vi++] = v;
	}
	buf->payload_len += total;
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
emit_row_from_snap(SiftCorrRowBuf *buf, const SiftCorrSnap *snap, int r,
				   uint64 src_gen, uint32 granule, uint16 kind, uint16 flags)
{
	uint16		nvals = 0;
	uint32		str_bytes = 0;
	uint32		total;
	uint32		off;
	SiftCorrRowHdr hdr;
	SiftCorrVal *vals;
	uint8	   *strs;
	uint32		soff = 0;
	uint16		vi = 0;

	if (buf == NULL || !buf->enabled || buf->overflow)
		return;
	for (int c = 0; c < snap->ncols; c++)
	{
		if (snap->isnull[c] == NULL)
			continue;
		nvals++;
		if (snap->kinds[c] == SIFT_CELL_STR && !snap->isnull[c][r])
			str_bytes += snap->slen[c][r];
	}
	total = (uint32) sizeof(SiftCorrRowHdr) + (uint32) nvals * (uint32) sizeof(SiftCorrVal) + str_bytes;
	if (!reserve_corr(buf, total))
		return;
	off = buf->payload_len;
	hdr = (SiftCorrRowHdr) {.nvals = nvals, .flags = 0, .str_bytes = str_bytes};
	memcpy(buf->payload + off, &hdr, sizeof(hdr));
	vals = (SiftCorrVal *) (buf->payload + off + sizeof(hdr));
	strs = buf->payload + off + sizeof(hdr) + (uint32) nvals * (uint32) sizeof(SiftCorrVal);
	for (int c = 0; c < snap->ncols; c++)
	{
		SiftCorrVal v = {.leaf = (uint16) c, .kind = (uint8) snap->kinds[c]};

		if (snap->isnull[c] == NULL)
			continue;
		v.isnull = snap->isnull[c][r] ? 1 : 0;
		if (!v.isnull)
		{
			if (snap->kinds[c] == SIFT_CELL_F8)
				memcpy(&v.val, &snap->f[c][r], sizeof(double));
			else if (snap->kinds[c] == SIFT_CELL_STR)
			{
				uint32		len = snap->slen[c][r];

				v.str_len = len;
				v.val = (int64) soff;
				if (len > 0)
					memcpy(strs + soff, snap->s[c][r], len);
				soff += len;
			}
			else
				v.val = snap->i[c][r];
		}
		vals[vi++] = v;
	}
	buf->payload_len += total;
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
		fold == NULL || sift_compact_fold == NULL || !sift_compact_fold->folds_granule(fold, src_gen, granule))
		return NULL;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift corr snap");
	old = MemoryContextSwitchTo(cx);
	snap = palloc0_object(SiftCorrSnap);
	snap->cx = cx;
	snap->n = one->n;
	snap->ncols = one->ncols;
	snap->kinds = palloc_array(SiftCellKind, one->ncols);
	memcpy(snap->kinds, one->kinds, (Size) one->ncols * sizeof(SiftCellKind));
	snap->i = palloc0_array(int64 *, one->ncols);
	snap->f = palloc0_array(double *, one->ncols);
	snap->s = palloc0_array(char **, one->ncols);
	snap->slen = palloc0_array(uint32 *, one->ncols);
	snap->isnull = palloc0_array(bool *, one->ncols);
	for (int c = 0; c < one->ncols; c++)
	{
		if (sift_rowbuf_is_child(one, c) || sift_rowbuf_is_group(one, c) || !corr_kind_supported(one->kinds[c]))
			continue;
		snap->isnull[c] = palloc_array(bool, one->n);
		memcpy(snap->isnull[c], one->isnull[c], (Size) one->n * sizeof(bool));
		if (one->kinds[c] == SIFT_CELL_F8)
		{
			snap->f[c] = palloc_array(double, one->n);
			memcpy(snap->f[c], one->f[c], (Size) one->n * sizeof(double));
		}
		else if (one->kinds[c] == SIFT_CELL_STR)
		{
			snap->s[c] = palloc0_array(char *, one->n);
			snap->slen[c] = palloc_array(uint32, one->n);
			memcpy(snap->slen[c], one->slen[c], (Size) one->n * sizeof(uint32));
			for (int r = 0; r < one->n; r++)
				if (!one->isnull[c][r] && one->slen[c][r] > 0)
				{
					snap->s[c][r] = palloc(one->slen[c][r]);
					memcpy(snap->s[c][r], one->s[c][r], one->slen[c][r]);
				}
		}
		else
		{
			snap->i[c] = palloc_array(int64, one->n);
			memcpy(snap->i[c], one->i[c], (Size) one->n * sizeof(int64));
		}
	}
	MemoryContextSwitchTo(old);
	return snap;
}

static bool
row_changed(const SiftCorrSnap *snap, const SiftRowBuf *after, int r)
{
	for (int c = 0; c < snap->ncols; c++)
	{
		if (snap->isnull[c] == NULL)
			continue;
		if (snap->isnull[c][r] != after->isnull[c][r])
			return true;
		if (snap->isnull[c][r])
			continue;
		if (snap->kinds[c] == SIFT_CELL_F8)
		{
			uint64		a, b;

			memcpy(&a, &snap->f[c][r], sizeof(double));
			memcpy(&b, &after->f[c][r], sizeof(double));
			if (a != b)
				return true;
		}
		else if (snap->kinds[c] == SIFT_CELL_STR)
		{
			if (snap->slen[c][r] != after->slen[c][r])
				return true;
			if (snap->slen[c][r] > 0 && memcmp(snap->s[c][r], after->s[c][r], snap->slen[c][r]) != 0)
				return true;
		}
		else if (snap->i[c][r] != after->i[c][r])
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
