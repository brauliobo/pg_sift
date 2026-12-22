/* check-memory: allow-allocs image dictionaries are bounded by the aggregate byte cap */
#include "postgres.h"

#include "col/f2/compact/hybrid.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/engine.h"
#include "col/f2/preagg/image.h"
#include "col/f2/preagg/merge.h"
#include "col/granule/int.h"
#include "core/memtrack.h"

struct SiftPreaggImage
{
	SiftPreaggEngine engine;
	SiftPartBuf bytes;
	SiftPartBuf offsets;
	SiftDictEnc provisional;
};

typedef struct ImageEntry
{
	SiftPreaggImage *image;
	const char *bytes;
	uint32 len;
} ImageEntry;

static bool
image_equal(const void *arg, uint64 code)
{
	const ImageEntry *e = arg;
	const uint32 *off = (const uint32 *) e->image->offsets.data;

	return off[code + 1] - off[code] == e->len && memcmp(e->image->bytes.data + off[code], e->bytes, e->len) == 0;
}

static void
image_insert(const void *arg, uint64 code)
{
	const ImageEntry *e = arg;
	SiftPreaggImage *image = e->image;
	const uint32 end = image->bytes.len + e->len;
	MemoryContext old = MemoryContextSwitchTo(image->engine.cx);

	sift_part_buf_append(&image->bytes, e->bytes, e->len);
	sift_part_buf_append(&image->offsets, &end, sizeof(end));
	image->provisional.n = code + 1;
	MemoryContextSwitchTo(old);
}

SiftPreaggImage *
sift_preagg_images_begin(const Bitmapset *leaves, int ncols, const SiftDictEnc **dicts)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift preagg image dictionaries");
	SiftPreaggImage *images = palloc0_array(SiftPreaggImage, ncols);
	MemoryContext old = MemoryContextSwitchTo(cx);

	for (int c = -1; (c = bms_next_member(leaves, c)) >= 0;)
	{
		images[c].engine.cx = cx;
		sift_part_buf_reserve(&images[c].bytes, 1);
		sift_part_buf_zero(&images[c].offsets, sizeof(uint32));
		dicts[c] = &images[c].provisional;
	}
	MemoryContextSwitchTo(old);
	return images;
}

bool
sift_preagg_image_intern(SiftPreaggImage *images, int leaf, const char *bytes, uint32 len, uint32 *code_out)
{
	SiftPreaggImage *image = &images[leaf];
	const ImageEntry e = {image, bytes, len};
	uint64 code;

	if (image->bytes.len + e.len > SIFT_PAG_AGG_CAP)
		return false;
	code = sift_preagg_engine_group(&image->engine, hash_bytes_extended((const uint8 *) e.bytes, e.len, 0),
									&e, image_equal, image_insert, SIFT_DICT_PART_MAX);
	if (code == PG_UINT64_MAX || MemoryContextMemAllocated(image->engine.cx, false) > SIFT_PAG_AGG_CAP)
		return false;
	*code_out = (uint32) code;
	return true;
}

bool
sift_preagg_image_add_dict(SiftPreaggImage *images, int leaf, const SiftDictEnc *src, uint32 *remap_out)
{
	if (src == NULL)
		return true;
	for (uint32 i = 0; i < src->n; i++)
	{
		uint32 code = 0;

		if (!sift_preagg_image_intern(images, leaf, src->p[i], src->len[i], &code))
			return false;
		if (remap_out != NULL)
			remap_out[i] = code;
	}
	return true;
}

bool
sift_preagg_image_codes(SiftPreaggImage *images, int leaf, SiftColIn *col, int nrows,
						const bool *selected, bool strip_header, const SiftDictEnc *dict)
{
	SiftPreaggImage *image = images != NULL ? &images[leaf] : NULL;
	const uint32 prev_n = image != NULL ? image->provisional.n : 0;
	const char *prev_bytes = image != NULL ? image->bytes.data : NULL;
	uint32 *codes = palloc0_array(uint32, nrows);

	for (int r = 0; r < nrows; r++)
	{
		const char *bytes;
		uint32 header;

		if ((selected != NULL && !selected[r]) || (col->tag != NULL && col->tag[r] != 0) ||
			(col->isnull != NULL && col->isnull[r]))
			continue;
		bytes = col->s[r];
		header = !strip_header ? 0 : VARATT_IS_SHORT(bytes) ? VARHDRSZ_SHORT : VARHDRSZ;
		if (image != NULL)
		{
			if (!sift_preagg_image_intern(images, leaf, bytes + header, col->slen[r] - header, &codes[r]))
				return false;
		}
		else
		{
			Assert(dict != NULL);
			codes[r] = sift_dict_find(dict, bytes + header, col->slen[r] - header);
			if (codes[r] == PG_UINT32_MAX)
				return false;
		}
	}
	if (image != NULL && image->provisional.n > 0 &&
		(image->provisional.p == NULL || image->provisional.n != prev_n || image->bytes.data != prev_bytes))
	{
		const uint32 n = image->provisional.n;
		const uint32 *off = (const uint32 *) image->offsets.data;
		MemoryContext old = MemoryContextSwitchTo(image->engine.cx);
		const char **p = image->provisional.p != NULL ? repalloc_array((char **) image->provisional.p, const char *, n) :
			palloc_array(const char *, n);
		uint32 *len = image->provisional.len != NULL ? repalloc_array((uint32 *) image->provisional.len, uint32, n) :
			palloc_array(uint32, n);

		for (uint32 k = 0; k < n; k++)
		{
			p[k] = image->bytes.data + off[k];
			len[k] = off[k + 1] - off[k];
		}
		image->provisional.p = p;
		image->provisional.len = len;
		MemoryContextSwitchTo(old);
	}
	col->dcode = codes;
	return true;
}

bool
sift_preagg_images_finish(SiftPreaggImage *images, const Bitmapset *leaves, const SiftDictEnc **dicts)
{
	for (int c = -1; (c = bms_next_member(leaves, c)) >= 0;)
	{
		const SiftPreaggImage *d = &images[c];
		const SiftPartDict image = {.n = d->provisional.n,.off = (uint32 *) d->offsets.data,.bytes = d->bytes.data};
		SiftDictEnc *sorted;

		if (!sift_preagg_sort_dictionary(&image, &sorted))
			return false;
		dicts[c] = sorted;
	}
	return true;
}

bool
sift_preagg_remap_prior_image_key(void *arg, int leaf, int64 *key)
{
	const SiftPreaggPriorImageRemap *ctx = arg;
	uint32		old_code;
	uint32		new_code = 0;

	if (leaf < 0 || leaf >= ctx->ncols || !bms_is_member(leaf, ctx->local))
		return true;
	if (ctx->prior_dicts == NULL || ctx->prior_dicts[leaf] == NULL)
		return false;
	old_code = (uint32) *key;
	if (old_code >= ctx->prior_dicts[leaf]->n)
		return false;
	if (!sift_preagg_image_intern(ctx->images, leaf,
								  ctx->prior_dicts[leaf]->p[old_code],
								  ctx->prior_dicts[leaf]->len[old_code],
								  &new_code))
		return false;
	*key = (int64) new_code;
	return true;
}
