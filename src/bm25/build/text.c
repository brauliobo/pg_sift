#include "bm25/build/int.h"
#include "bm25/build/decode.h"

#include "access/detoast.h"
#include "access/table.h"
#include "access/toast_compression.h"

#include "core/catname.h"

typedef struct ToastInput
{
	Relation rel;
	Oid value;
	const uint8 *data;
	int len;
	int off;
	int end;
	struct varlena *slice;
} ToastInput;

static bool
toast_copy(void *arg, uint8 *dst, int len)
{
	ToastInput *in = arg;

	if (len > in->len - in->off)
		return false;
	while (len > 0)
	{
		if (in->off == in->end)
		{
			int take = Min(BLCKSZ, in->len - in->off);

			table_relation_fetch_toast_slice(in->rel, in->value, in->len, in->off, take, in->slice);
			in->data = (const uint8 *) VARDATA(in->slice);
			in->end += take;
		}
		int take = Min(len, in->end - in->off);

		memcpy(dst, in->data, take);
		in->data += take;
		in->off += take;
		dst += take;
		len -= take;
	}
	return true;
}

static void
toast_write(void *arg, const uint8 *src, int len)
{
	CHECK_FOR_INTERRUPTS();
	sift_build_text_write(arg, src, len);
}

struct varlena *
sift_build_datum(Datum value)
{
	struct varlena *datum = (struct varlena *) DatumGetPointer(value);

	if (VARATT_IS_EXTERNAL_INDIRECT(datum))
	{
		struct varatt_indirect indirect;

		VARATT_EXTERNAL_GET_POINTER(indirect, datum);
		return indirect.pointer;
	}
	return datum;
}

void
sift_build_varlena(BuildText *out, struct varlena *t)
{
	ToastInput in = {0};
	ToastCompressionId codec = TOAST_INVALID_COMPRESSION_ID;
	int size = toast_raw_datum_size(PointerGetDatum(t)) - VARHDRSZ;

	if (VARATT_IS_EXTERNAL_ONDISK(t))
	{
		struct varatt_external toast;

		VARATT_EXTERNAL_GET_POINTER(toast, t);
		in.rel = table_open(sift_rel_must_exist(toast.va_toastrelid), AccessShareLock);
		in.value = toast.va_valueid;
		in.len = VARATT_EXTERNAL_GET_EXTSIZE(toast);
		in.slice = palloc(VARHDRSZ + BLCKSZ);
		if (VARATT_EXTERNAL_IS_COMPRESSED(toast))
		{
			codec = VARATT_EXTERNAL_GET_COMPRESS_METHOD(toast);
			uint32 header;

			SIFT_INVARIANT(toast_copy(&in, (uint8 *) &header, sizeof(header)), "sift: truncated toast header for build");
		}
	}
	else if (VARATT_IS_COMPRESSED(t))
	{
		in.data = (const uint8 *) VARDATA_4B_C(t);
		in.end = in.len = VARSIZE(t) - VARHDRSZ - sizeof(uint32);
		codec = VARDATA_COMPRESSED_GET_COMPRESS_METHOD(t);
	}
	else
	{
		sift_build_text_write(out, VARDATA_ANY(t), size);
		return;
	}
	if (codec != TOAST_INVALID_COMPRESSION_ID)
	{
		int window = codec == TOAST_PGLZ_COMPRESSION_ID ? 4096 : 65536;
		uint8 *history = palloc(window);
		uint8 *chunk = palloc(BLCKSZ);

		SIFT_INVARIANT(sift_toast_decode(codec, size, history, chunk, toast_copy, &in, toast_write, out),
					   "sift: invalid compressed toast input for build");
		MEM_SAMPLE();
		pfree(chunk);
		pfree(history);
	}
	else
	{
		uint8 bytes[BLCKSZ];

		while (in.off < in.len)
		{
			int count = Min(BLCKSZ, in.len - in.off);

			CHECK_FOR_INTERRUPTS();
			SIFT_INVARIANT(toast_copy(&in, bytes, count), "sift: truncated toast input for build");
			sift_build_text_write(out, bytes, count);
		}
	}
	if (in.rel)
	{
		pfree(in.slice);
		table_close(in.rel, AccessShareLock);
	}
}

static void
read_flat(void *arg, int offset, uint8 *dst, int len)
{
	memcpy(dst, (const uint8 *) arg + offset, len);
}

static void
read_file(void *arg, int offset, uint8 *dst, int len)
{
	BufFile *file = arg;

	SIFT_INVARIANT(BufFileSeek(file, 0, offset, SEEK_SET) == 0, "sift: could not seek in build text");
	BufFileReadExact(file, dst, len);
}

void
sift_build_text_write(BuildText *out, const void *src, int len)
{
	SIFT_INVARIANT(len < MaxAllocSize - out->len, "sift: a build document exceeds the maximum text size");
	if (out->file)
		BufFileWrite(out->file, (void *) src, len);
	else if (len <= out->cap - out->len)
	{
		if (len)
			memcpy(out->buf + out->len, src, len);
	}
	else
	{
		out->file = BufFileCreateTemp(false);
		if (out->len)
			BufFileWrite(out->file, out->buf, out->len);
		BufFileWrite(out->file, (void *) src, len);
	}
	out->len += len;
}

uint32
sift_build_text(BuildState *bs, const BuildText *source, const Datum *values, const bool *isnull,
				SiftTermEmit emit, void *arg)
{
	int n = IndexRelationGetNumberOfKeyAttributes(bs->index);
	uint8 buf[BLCKSZ];

	if (source)
		return sift_analyze_source(bs->an, source->len, source->file ? read_file : read_flat,
								   source->file ? (void *) source->file : source->buf, buf, BLCKSZ, emit, arg);
	if (n == 1 && !isnull[0])
	{
		struct varlena *t = sift_build_datum(values[0]);

		if (!VARATT_IS_EXTERNAL(t) && !VARATT_IS_COMPRESSED(t))
			return sift_analyze_source(bs->an, VARSIZE_ANY_EXHDR(t), read_flat, VARDATA_ANY(t), buf, BLCKSZ, emit, arg);
	}
	BuildText out = {0};

	for (int i = 0; i < n; i++)
	{
		if (i > 0)
			sift_build_text_write(&out, &(char) {SIFT_FIELD_SEP}, 1);
		if (!isnull[i])
			sift_build_varlena(&out, sift_build_datum(values[i]));
	}
	uint32 dl = sift_analyze_source(bs->an, out.len, read_file, out.file, buf, BLCKSZ, emit, arg);

	if (out.file)
		BufFileClose(out.file);
	return dl;
}
