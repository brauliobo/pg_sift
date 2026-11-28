/*
 * col/arr_img.c - the walk of the image of an array (col/arr_img.h): the ArrayType of PostgreSQL as it is stored, a 4 byte uncompressed varlena header, ndim, dataoffset, the element type, the
 * dimensions and the lower bounds, the bitmap of the non-NULL elements when dataoffset is not 0, then the elements (a NULL one takes no room). Offsets are relative to the start of the image,
 * so the image may sit at any address; every field is read with memcpy.
 */
#include "core/host.h"

#include "col/arr_img.h"

#define ARR_HDR			16				/* sizeof(ArrayType): vl_len_, ndim, dataoffset, elemtype */
#define ARR_MAXDIM		6
#define ARR_OID_TEXT	25
#define ARR_OID_VARCHAR	1043
#define ARR_OID_INT4	23
#define ARR_OID_INT8	20
#define ARR_ALIGN4(x)	(((x) + 3) & ~(uint64) 3)
#define ARR_ALIGN8(x)	(((x) + 7) & ~(uint64) 7)

static uint32
rd32(const uint8 *p)
{
	uint32		v;

	memcpy(&v, p, sizeof(v));
	return v;
}

static bool
elem_type_ok(SiftArrKind kind, uint32 oid)
{
	return kind == SIFT_ARR_TEXT ? (oid == ARR_OID_TEXT || oid == ARR_OID_VARCHAR) : oid == (kind == SIFT_ARR_INT4 ? ARR_OID_INT4 : ARR_OID_INT8);
}

bool
sift_arr_img_open(SiftArrImg *a, SiftArrKind kind, const uint8 *img, uint32 img_len)
{
#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ != __ORDER_LITTLE_ENDIAN__
	return false;
#else
	uint32		vl;
	int32		ndim,
				dataoff;
	uint64		nitems = 1,
				hdr;

	if (img_len < ARR_HDR || (img[0] & 3) != 0)
		return false;
	vl = rd32(img) >> 2;
	if (vl < ARR_HDR || vl > img_len)
		return false;
	ndim = (int32) rd32(img + 4);
	dataoff = (int32) rd32(img + 8);
	if (ndim < 0 || ndim > ARR_MAXDIM || !elem_type_ok(kind, rd32(img + 12)))
		return false;
	*a = (SiftArrImg) {.p = img,.len = vl,.kind = kind};
	if (ndim == 0)
		return true;
	hdr = ARR_HDR + 8 * (uint64) ndim;
	if (hdr > vl)
		return false;
	for (int d = 0; d < ndim; d++)
	{
		int32		dim = (int32) rd32(img + ARR_HDR + 4 * d);

		if (dim < 0 || (nitems *= (uint64) dim) > INT32_MAX)
			return false;
	}
	a->nitems = (uint32) nitems;
	if (dataoff != 0)
	{
		if (dataoff < 0 || (uint64) dataoff < hdr + (nitems + 7) / 8 || (uint64) dataoff > vl)
			return false;
		a->nullmap = img + hdr;
		a->pos = (uint64) dataoff;
	}
	else
		a->pos = ARR_ALIGN8(hdr);
	return true;
#endif
}

/* the text element at the position of the walk: false when the image does not hold it */
static bool
text_elem(SiftArrImg *a, const uint8 **p, uint32 *len)
{
	uint64		total;
	uint32		hdr;

	if (a->pos < a->len && a->p[a->pos] == 0)
		a->pos = ARR_ALIGN4(a->pos);
	if (a->pos >= a->len)
		return false;
	if (a->p[a->pos] & 1)
	{
		if ((total = a->p[a->pos] >> 1) < 1)
			return false;
		*p = a->p + a->pos + 1;
		*len = (uint32) total - 1;
	}
	else
	{
		if (a->pos + 4 > a->len || ((hdr = rd32(a->p + a->pos)) & 3) != 0 || (total = hdr >> 2) < 4)
			return false;
		*p = a->p + a->pos + 4;
		*len = (uint32) total - 4;
	}
	if (a->pos + total > a->len)
		return false;
	a->pos += total;
	return true;
}

SiftArrStep
sift_arr_img_next(SiftArrImg *a, const uint8 **p, uint32 *len, int64 *v)
{
	const uint64 w = a->kind == SIFT_ARR_INT4 ? 4 : 8;

	if (a->idx >= a->nitems)
		return SIFT_ARR_END;
	if (a->nullmap != NULL && !((a->nullmap[a->idx >> 3] >> (a->idx & 7)) & 1))
		return a->idx++, SIFT_ARR_NULL;
	a->idx++;
	if (a->kind == SIFT_ARR_TEXT)
		return text_elem(a, p, len) ? SIFT_ARR_VALUE : SIFT_ARR_BAD;
	if (a->pos + w > a->len)
		return SIFT_ARR_BAD;
	if (a->kind == SIFT_ARR_INT4)
	{
		int32		x;

		memcpy(&x, a->p + a->pos, sizeof(x));
		*v = x;
	}
	else
		memcpy(v, a->p + a->pos, sizeof(*v));
	a->pos += w;
	return SIFT_ARR_VALUE;
}
