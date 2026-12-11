#include "bm25/build/native.h"

#include "utils/jsonb.h"
#include "utils/numeric.h"

/* A JSON string body as escape_json writes it, into dst of 6 bytes per input byte at most */
static int
json_escape(char *dst, const uint8 *src, int len)
{
	static const char named[] = {['\b'] = 'b', ['\f'] = 'f', ['\n'] = 'n', ['\r'] = 'r', ['\t'] = 't', ['"'] = '"', ['\\'] = '\\'};
	char *p = dst;

	for (int i = 0; i < len; i++)
	{
		uint8 c = src[i];

		if (c < sizeof(named) && named[c])
			p += sprintf(p, "\\%c", named[c]);
		else if (c < ' ')
			p += sprintf(p, "\\u%04x", c);
		else
			*p++ = c;
	}
	return p - dst;
}

static void
json_string(BuildText *out, BuildDatum *src, int off, const char *str, int len)
{
	uint8 bytes[512];
	char escaped[6 * sizeof(bytes) + 1];

	sift_build_text_write(out, "\"", 1);
	for (int i = 0; i < len;)
	{
		int n = Min(len - i, sizeof(bytes));

		CHECK_FOR_INTERRUPTS();
		if (src)
			sift_build_datum_read(src, off + i, bytes, n);
		sift_build_text_write(out, escaped, json_escape(escaped, src ? bytes : (const uint8 *) str + i, n));
		i += n;
	}
	sift_build_text_write(out, "\"", 1);
}

static void
json_number(BuildText *out, Numeric number)
{
	char *str = DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(number)));

	sift_build_text_write(out, str, strlen(str));
	MEM_SAMPLE();
	pfree(str);
}

static void
json_atom(BuildText *out, JsonbValue *v)
{
	if (v->type == jbvString)
		json_string(out, NULL, 0, v->val.string.val, v->val.string.len);
	else if (v->type == jbvNumeric)
		json_number(out, v->val.numeric);
	else if (v->type == jbvBool && !v->val.boolean)
		sift_build_text_write(out, "false", 5);
	else
		sift_build_text_write(out, v->type == jbvNull ? "null" : "true", 4);
}

/* JsonbIterator requires contiguous storage. Use it for small resident containers. */
static void
json_resident(BuildText *out, Jsonb *jb)
{
	JsonbIterator *it = JsonbIteratorInit(&jb->root);
	JsonbValue v;
	JsonbIteratorToken token;
	bool first = true;
	bool scalar = JB_ROOT_IS_SCALAR(jb);

	while ((token = JsonbIteratorNext(&it, &v, false)) != WJB_DONE)
	{
		CHECK_FOR_INTERRUPTS();
		switch (token)
		{
			case WJB_BEGIN_ARRAY:
			case WJB_BEGIN_OBJECT:
				if (!first)
					sift_build_text_write(out, ", ", 2);
				if (!scalar)
					sift_build_text_write(out, token == WJB_BEGIN_ARRAY ? "[" : "{", 1);
				first = true;
				break;
			case WJB_END_ARRAY:
			case WJB_END_OBJECT:
				if (!scalar)
					sift_build_text_write(out, token == WJB_END_ARRAY ? "]" : "}", 1);
				first = false;
				break;
			case WJB_KEY:
			case WJB_ELEM:
				if (!first)
					sift_build_text_write(out, ", ", 2);
				json_atom(out, &v);
				if (token == WJB_KEY)
					sift_build_text_write(out, ": ", 2);
				first = token == WJB_KEY;
				break;
			case WJB_VALUE:
				json_atom(out, &v);
				first = false;
				break;
			default:
				pg_unreachable();
		}
	}
}

typedef struct JsonFrame
{
	int entries;
	int data;
	int count;
	int next;
	int keys;
	int values;
	bool object;
	bool scalar;
} JsonFrame;

static JEntry
json_entry(BuildDatum *src, int entries, int i)
{
	JEntry entry;

	sift_build_datum_read(src, entries + i * sizeof(JEntry), &entry, sizeof(entry));
	return entry;
}

static JsonFrame
json_begin(BuildText *out, BuildDatum *src, int base)
{
	uint32 header;

	sift_build_datum_read(src, base, &header, sizeof(header));
	JsonFrame f = {
		.entries = base + sizeof(header), .count = header & JB_CMASK,
		.object = (header & JB_FOBJECT) != 0, .scalar = (header & JB_FSCALAR) != 0,
	};

	f.data = f.entries + f.count * (f.object ? 2 : 1) * sizeof(JEntry);
	if (f.object)
	{
		/* The first value follows the last key. Find the last stored end offset. */
		int end = 0;

		for (int i = f.count - 1; i >= 0; i--)
		{
			JEntry e = json_entry(src, f.entries, i);

			end += JBE_OFFLENFLD(e);
			if (JBE_HAS_OFF(e))
				break;
		}
		f.values = end;
	}
	if (!f.scalar)
		sift_build_text_write(out, f.object ? "{" : "[", 1);
	return f;
}

static void
json_slice_atom(BuildText *out, BuildDatum *src, JEntry e, int off, int len)
{
	if (JBE_ISSTRING(e))
		json_string(out, src, off, NULL, len);
	else if (JBE_ISNUMERIC(e))
	{
		int pad = INTALIGN(off) - off;
		Numeric number = palloc(len - pad);

		sift_build_datum_read(src, off + pad, number, len - pad);
		json_number(out, number);
		pfree(number);
	}
	else if (JBE_ISBOOL_FALSE(e))
		sift_build_text_write(out, "false", 5);
	else
		sift_build_text_write(out, JBE_ISNULL(e) ? "null" : "true", 4);
}

static void
json_frame_seek(BufFile *file, int depth)
{
	SIFT_INVARIANT(BufFileSeek(file, 0, (off_t) depth * sizeof(JsonFrame), SEEK_SET) == 0,
				   "sift: could not seek in JSON build frames");
}

static void
json_slices(BuildText *out, BuildDatum *src)
{
	JsonFrame parents[32];
	JsonFrame f = json_begin(out, src, 0);
	BufFile *stack = NULL;
	int depth = 0;

	for (;;)
	{
		CHECK_FOR_INTERRUPTS();
		if (f.next == f.count)
		{
			if (!f.scalar)
				sift_build_text_write(out, f.object ? "}" : "]", 1);
			if (!depth)
				break;
			if (--depth < lengthof(parents))
				f = parents[depth];
			else
			{
				json_frame_seek(stack, depth);
				BufFileReadExact(stack, &f, sizeof(f));
			}
			continue;
		}
		if (f.next)
			sift_build_text_write(out, ", ", 2);
		if (f.object)
		{
			JEntry key = json_entry(src, f.entries, f.next);
			int off = f.keys;

			JBE_ADVANCE_OFFSET(f.keys, key);
			json_string(out, src, f.data + off, NULL, f.keys - off);
			sift_build_text_write(out, ": ", 2);
		}
		JEntry e = json_entry(src, f.entries, f.next++ + (f.object ? f.count : 0));
		int off = f.values;

		JBE_ADVANCE_OFFSET(f.values, e);
		if (JBE_ISCONTAINER(e))
		{
			if (depth < lengthof(parents))
				parents[depth] = f;
			else
			{
				if (!stack)
					stack = BufFileCreateTemp(false);
				json_frame_seek(stack, depth);
				BufFileWrite(stack, &f, sizeof(f));
			}
			depth++;
			f = json_begin(out, src, INTALIGN(f.data + off));
		}
		else
			json_slice_atom(out, src, e, f.data + off, f.values - off);
	}
	if (stack)
		BufFileClose(stack);
}

void
sift_build_jsonb(BuildText *out, BuildDatum *src, struct varlena *datum)
{
	if (src->flat && src->spool.len <= 512)
	{
		Jsonb *jb = DatumGetJsonbP(PointerGetDatum(datum));

		json_resident(out, jb);
		if ((Pointer) jb != (Pointer) datum)
			pfree(jb);
	}
	else
		json_slices(out, src);
}
