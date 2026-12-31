#include "postgres.h"

#include "col/ffi.h"
#include "int.h"

static bool
dict_is(const SiftCDict *d, uint32 code, const char *s, uint32 len)
{
	return dict_len(d, code) == len && memcmp(d->bytes + d->off[code], s, len) == 0;
}

typedef struct SchemaInput
{
	const SiftColDef *defs;
	int			n;
} SchemaInput;

static void
create_schema(void *arg)
{
	const SchemaInput *in = arg;

	(void) sift_cschema_create(CurrentMemoryContext, in->defs, in->n);
}

typedef struct DictInput
{
	const char *bytes;
	Size		len;
	Size		used;
	SiftCDict  *dict;
} DictInput;

static void
parse_dict(void *arg)
{
	DictInput  *in = arg;

	in->dict = sift_cdict_parse(CurrentMemoryContext, in->bytes, in->len, &in->used);
}

typedef struct DictValue
{
	SiftCDict  *dict;
	const char *value;
} DictValue;

static void
intern_oversized(void *arg)
{
	const DictValue *in = arg;

	(void) sift_cdict_intern(in->dict, in->value, SIFT_COL_MAX_VALUE + 1);
}

/* A buffer with room for less than one more value. */
static StringInfoData
full_buffer(void)
{
	StringInfoData buf;

	initStringInfo(&buf);
	buf.len = MaxAllocSize - 1;
	return buf;
}

static void
full_schema(void *arg)
{
	StringInfoData buf = full_buffer();

	sift_cschema_serialize(arg, &buf);
}

static void
full_dict(void *arg)
{
	StringInfoData buf = full_buffer();

	sift_cdict_serialize(arg, NULL, 0, &buf);
}

static void
full_dict_blocks(void *arg)
{
	StringInfoData buf = full_buffer();

	sift_cdict_serialize(arg, NULL, DICT_BLOCKS, &buf);
}

static void
full_versions(void *arg)
{
	StringInfoData buf = full_buffer();

	sift_cver_encode(arg, 2, &buf);
}

static void
full_quantized_keys(void *arg)
{
	StringInfoData buf = full_buffer();

	(void) sift_gq_encode(arg, 2, 4, &buf);
}

static void
check_full_buffers(TCtx *t, const SiftColSchema *s, SiftCDict *d)
{
	struct
	{
		const char *what;
		void		(*write) (void *);
		void	   *arg;
	}			writers[] = {
		{"a schema", full_schema, (void *) s},
		{"a dictionary", full_dict, d},
		{"a dictionary in blocks", full_dict_blocks, d},
		{"row versions", full_versions, (uint32[2]) {1, 2}},
		{"quantized keys", full_quantized_keys, (int64[2]) {1, 900}},
	};

	for (int i = 0; i < lengthof(writers); i++)
		CHECK(t, error_code(writers[i].write, writers[i].arg) == ERRCODE_PROGRAM_LIMIT_EXCEEDED, "%s written to a full buffer without an error", writers[i].what);
}

void
check_schema(TCtx *t, const Case *c)
{
	const SiftColSchema *s = c->schema;
	StringInfoData buf;
	SiftColSchema *p;
	SiftColDef	defs[2];

	initStringInfo(&buf);
	sift_cschema_serialize(s, &buf);
	p = sift_cschema_parse(CurrentMemoryContext, buf.data, buf.len);
	CHECK(t, p != NULL && p->ncols == s->ncols && p->hash == s->hash && p->ngroups == s->ngroups, "schema parse");
	for (int i = 0; p != NULL && i < s->ncols; i++)
		CHECK(t, p->cols[i].id == s->cols[i].id && p->cols[i].parent == s->cols[i].parent && p->cols[i].kind == s->cols[i].kind &&
			  p->cols[i].store == s->cols[i].store && p->cols[i].attno == s->cols[i].attno && p->cols[i].type == s->cols[i].type &&
			  strcmp(p->cols[i].path, s->cols[i].path) == 0, "schema leaf %d", i);
	for (Size cut = 0; cut < buf.len; cut += 1 + RAND(t, 9))
		CHECK(t, sift_cschema_parse(CurrentMemoryContext, buf.data, cut) == NULL, "truncated schema (%zu bytes) parsed", cut);
	buf.data[8 + RAND(t, 4)] ^= 1;	/* the hash */
	CHECK(t, sift_cschema_parse(CurrentMemoryContext, buf.data, buf.len) == NULL, "schema with a wrong hash parsed");

	/* the hash covers everything but the flags */
	defs[0] = (SiftColDef) {0, -1, SIFT_COLK_SCALAR, SIFT_COLS_INT, 0, 1, SIFT_COLT_INT8, "total"};
	defs[1] = defs[0];
	defs[1].id = 1;
	defs[1].path = "total2";
	{
		SiftColSchema *a = sift_cschema_create(CurrentMemoryContext, defs, 2),
				   *b;

		defs[1].flags = SIFT_COLD_LOSSY;
		b = sift_cschema_create(CurrentMemoryContext, defs, 2);
		CHECK(t, a->hash == b->hash, "flags changed the schema hash");
		defs[1].path = "total3";
		b = sift_cschema_create(CurrentMemoryContext, defs, 2);
		CHECK(t, a->hash != b->hash, "path left the schema hash alone");
	}

	/* the stamps after the schema of a segment are read into arrays of SIFT_CONN_MAX_CONNECTIONS connections and SIFT_SCOPE_MAX scopes: a leaf list with more of either does not parse */
	{
		static const struct
		{
			uint16		flag;
			int			most;
		}			kinds[] = {{SIFT_COLD_FOUND, SIFT_CONN_MAX_CONNECTIONS}, {SIFT_COLD_SCOPE, SIFT_SCOPE_MAX}};
		SiftColDef	many[SIFT_CONN_MAX_CONNECTIONS + 4];
		SiftColSchema *m;

		for (int i = 0; i < lengthof(many); i++)
			many[i] = (SiftColDef) {i, -1, SIFT_COLK_SCALAR, SIFT_COLS_INT, 0, 1, SIFT_COLT_INT8, psprintf("k%02d", i)};
		m = sift_cschema_create(CurrentMemoryContext, many, lengthof(many));
		for (int k = 0; k < lengthof(kinds); k++)
			for (int flagged = kinds[k].most; flagged <= kinds[k].most + 1; flagged++)
			{
				StringInfoData ser;

				initStringInfo(&ser);
				sift_cschema_serialize(m, &ser);
				for (int i = 0; i < flagged; i++)
					memcpy(ser.data + 3 * sizeof(uint32) + i * (16 + 3) + 6, &kinds[k].flag, sizeof(uint16));
				CHECK(t, (sift_cschema_parse(CurrentMemoryContext, ser.data, ser.len) != NULL) == (flagged == kinds[k].most), "%d leaves of flag 0x%x parsed or refused wrongly", flagged,
					  kinds[k].flag);
			}
	}

	/* invalid leaf lists */
	defs[0].parent = 0;
	CHECK(t, error_code(create_schema, &(SchemaInput) {defs, 1}) == ERRCODE_INVALID_PARAMETER_VALUE, "self parent accepted");
	defs[0].parent = -1;
	defs[1].id = 5;
	CHECK(t, error_code(create_schema, &(SchemaInput) {defs, 2}) == ERRCODE_INVALID_PARAMETER_VALUE, "bad id accepted");
	defs[1].id = 1;
	defs[1].parent = 0;
	CHECK(t, error_code(create_schema, &(SchemaInput) {defs, 2}) == ERRCODE_INVALID_PARAMETER_VALUE, "child of a scalar accepted");
	defs[1].parent = -1;
	defs[1].kind = SIFT_COLK_GROUP;
	defs[1].store = SIFT_COLS_STR;
	CHECK(t, error_code(create_schema, &(SchemaInput) {defs, 2}) == ERRCODE_INVALID_PARAMETER_VALUE, "string group accepted");
	CHECK(t, error_code(create_schema, &(SchemaInput) {defs, 0}) == ERRCODE_INVALID_PARAMETER_VALUE, "empty schema accepted");
}

static void
built_nop(SiftCDict *d, void *arg)
{
}

/*
 * The string list form of a dictionary (policies auto, none, lz4, zstd): the same codes come back, and damaged bytes are refused or read
 * as a valid dictionary, never read past their end. Draws from a generator of its own: the rounds that follow keep theirs.
 */
static void
check_dict_strs(TCtx *t, SiftCDict *d, char **str, const uint32 *len, uint32 n, const StringInfoData *plain)
{
	static const char *const specs[] = {"auto", "none", "lz4", "zstd"};
	pg_prng_state rng;

	pg_prng_seed(&rng, n);
	/* the plain form: every truncation is refused */
	for (Size cut = 0; cut + 1 < (Size) plain->len; cut += 1 + pg_prng_uint64_range(&rng, 0, Max(49, plain->len / 32)))
		CHECK(t, sift_cdict_parse(CurrentMemoryContext, plain->data, cut, &(Size) {0}) == NULL, "truncated dictionary (%zu bytes) parsed", cut);
	for (int k = 0; k < 4; k++)
	{
		SiftCcPolicy pol;
		StringInfoData buf;
		SiftCDict  *p;
		Size		used = 0;

		CHECK(t, sift_cc_policy_parse(specs[k], &pol) == NULL, "policy %s", specs[k]);
		if (pol.mode == SIFT_CCM_LAYER && !sift_colz_available(pol.alg))
			continue;
		initStringInfo(&buf);
		sift_cdict_serialize(d, &pol, 0, &buf);
		CHECK(t, buf.len <= plain->len, "dictionary (%s) of %d bytes is larger than the plain form of %d", specs[k], buf.len, plain->len);
		p = sift_cdict_parse(CurrentMemoryContext, buf.data, buf.len, &used);
		CHECK(t, p != NULL && used == (Size) buf.len && p->n == d->n && p->nbytes == d->nbytes, "dictionary (%s) parse", specs[k]);
		for (uint32 i = 0; p != NULL && i < n; i += 1 + (uint32) pg_prng_uint64_range(&rng, 0, 4))
			CHECK(t, sift_cdict_find(p, str[i], len[i]) == sift_cdict_find(d, str[i], len[i]), "dictionary (%s) code", specs[k]);
		/* the table of a dictionary that is shared is made by the second search, for the server; one that is not, after a few */
		if (k == 0 && p != NULL)
		{
			SiftCDict  *own = sift_cdict_parse(CurrentMemoryContext, buf.data, buf.len, &used),
					   *shared = sift_cdict_parse(CurrentMemoryContext, buf.data, buf.len, &used);

			shared->built = built_nop;
			for (int i = 0; i < 2; i++)
			{
				(void) sift_cdict_find(own, str[0], len[0]);
				(void) sift_cdict_find(shared, str[0], len[0]);
			}
			CHECK(t, own->slots == NULL && shared->slots != NULL, "dictionary table after two searches: own %p, shared %p", (void *) own->slots, (void *) shared->slots);
		}
		for (int rounds = 0; rounds < 10; rounds++)
		{
			char	   *bad = memcpy(palloc(buf.len), buf.data, buf.len);
			Size		cut = buf.len;

			if (pg_prng_bool(&rng))
				bad[pg_prng_uint64_range(&rng, 0, buf.len - 1)] ^= (char) (1 << pg_prng_uint64_range(&rng, 0, 7));
			else
				cut = pg_prng_uint64_range(&rng, 0, buf.len - 1);
			DictInput	in = {.bytes = bad, .len = cut};

			(void) pgshim_try(parse_dict, &in);
			CHECK(t, in.dict == NULL || in.used <= cut, "damaged dictionary consumed %zu of %zu bytes", in.used, cut);
			pfree(bad);
		}
	}
	/* the forms read in place, raw and with compressed blocks, with and without the order: the same dictionary back, and no damage that parses is out of range */
	for (int z = 0; z < 8; z++)
	{
		SiftCcPolicy zpol;
		StringInfoData buf;
		SiftCDict  *p;
		Size		used = 0;
		uint32		form = z & 2 ? DICT_LOOKUP : DICT_BLOCKS;

		d->hashed = (z & 4) != 0;
		initStringInfo(&buf);
		CHECK(t, sift_cc_policy_parse("zstd", &zpol) == NULL, "policy zstd");
		sift_cdict_serialize(d, z & 1 ? &zpol : NULL, form, &buf);
		p = sift_cdict_parse(CurrentMemoryContext, buf.data, buf.len, &used);
		CHECK(t, p != NULL && used == (Size) buf.len && p->n == d->n && p->nbytes == d->nbytes && p->blocked && (p->sorted != NULL) == (form == DICT_LOOKUP), "lookup dictionary parse");
		for (uint32 i = 0; p != NULL && i < n; i += 1 + (uint32) pg_prng_uint64_range(&rng, 0, 4))
			CHECK(t, sift_cdict_find(p, str[i], len[i]) == sift_cdict_find(d, str[i], len[i]), "lookup dictionary code");
		for (uint32 i = 1; p != NULL && p->sorted != NULL && i < p->n; i++)
		{
			uint32		alen,
						blen;
			const char *a = sift_cdict_str(p, p->sorted[i - 1], &alen),
					   *b = sift_cdict_str(p, p->sorted[i], &blen);

			CHECK(t, sift_cstr_cmp(a, alen, b, blen) < 0, "lookup dictionary order");
		}
		for (Size cut = 0; cut + 1 < (Size) buf.len; cut += 1 + pg_prng_uint64_range(&rng, 0, Max(49, buf.len / 32)))
			CHECK(t, sift_cdict_parse(CurrentMemoryContext, buf.data, cut, &(Size) {0}) == NULL, "truncated lookup dictionary (%zu bytes) parsed", cut);
		for (int rounds = 0; rounds < 20; rounds++)
		{
			char	   *bad = memcpy(palloc(buf.len), buf.data, buf.len);

			bad[pg_prng_uint64_range(&rng, 0, buf.len - 1)] ^= (char) (1 << pg_prng_uint64_range(&rng, 0, 7));
			DictInput	in = {.bytes = bad, .len = buf.len};
			SiftCDict  *q;

			(void) pgshim_try(parse_dict, &in);
			q = in.dict;
			CHECK(t, q == NULL || in.used <= (Size) buf.len, "damaged lookup dictionary consumed %zu bytes", in.used);
			for (uint32 i = 0; q != NULL && q->sorted != NULL && i < q->n; i++)
				CHECK(t, q->sorted[i] < q->n, "damaged lookup dictionary has an order out of range");
			pfree(bad);
		}
	}
	d->hashed = false;
}

void
check_dict(TCtx *t)
{
	SiftCDict  *d = sift_cdict_create(CurrentMemoryContext),
			   *p;
	uint32		n = 1 + RAND(t, 3000);
	char	  **str = palloc(n * sizeof(char *));
	uint32	   *len = palloc(n * sizeof(uint32));
	uint32		distinct = 0;
	StringInfoData buf;
	SiftColDict view;
	Size		used = 0;

	for (uint32 i = 0; i < n; i++)
	{
		uint32		l = RAND(t, 6) == 0 ? RAND(t, SIFT_COL_DICT_MAX_ENTRY + 1) : RAND(t, 6);
		uint32		code;

		str[i] = palloc(l + 1);
		for (uint32 j = 0; j < l; j++)
			str[i][j] = (char) RAND(t, RAND(t, 2) ? 3 : 256);
		len[i] = l;
		code = sift_cdict_intern(d, str[i], l);
		CHECK(t, code <= distinct, "code %u past %u", code, distinct);
		distinct = Max(distinct, code + 1);
		CHECK(t, sift_cdict_find(d, str[i], l) == code, "find after intern");
	}
	CHECK(t, d->n == distinct, "dictionary of %u codes, %u distinct", d->n, distinct);
	for (uint32 i = 0; i < n; i++)
	{
		int64		code = sift_cdict_find(d, str[i], len[i]);

		CHECK(t, code >= 0 && dict_is(d, (uint32) code, str[i], len[i]), "stored string differs");
	}
	{
		char		absent[200];

		memset(absent, 'Z', sizeof(absent));
		CHECK(t, sift_cdict_find(d, absent, sizeof(absent)) == -1, "find of an absent value");
	}
	CHECK(t, error_code(intern_oversized, &(DictValue) {d, str[0]}) == ERRCODE_PROGRAM_LIMIT_EXCEEDED, "a value over 1 GB accepted");

	check_full_buffers(t, sift_cschema_create(CurrentMemoryContext, &(SiftColDef) {0, -1, SIFT_COLK_SCALAR, SIFT_COLS_INT, 0, 1, SIFT_COLT_INT8, "k"}, 1), d);

	initStringInfo(&buf);
	appendStringInfoString(&buf, "pad");
	resetStringInfo(&buf);
	sift_cdict_serialize(d, NULL, 0, &buf);
	p = sift_cdict_parse(CurrentMemoryContext, buf.data, buf.len, &used);
	CHECK(t, p != NULL && used == (Size) buf.len && p->n == d->n, "dictionary parse");
	for (uint32 i = 0; p != NULL && i < n; i += 1 + RAND(t, 5))
		CHECK(t, sift_cdict_find(p, str[i], len[i]) == sift_cdict_find(d, str[i], len[i]), "parsed dictionary code");
	if (p)
	{
		sift_cdict_view(p, 77, &view);
		CHECK(t, view.n == p->n && view.id == 77 && (p->n == 0 || SIFT_COL_DICT_LEN(&view, p->n - 1) == dict_len(p, p->n - 1)), "dictionary view");
		/* a parsed dictionary keeps interning */
		CHECK(t, sift_cdict_intern(p, str[0], len[0]) == sift_cdict_find(d, str[0], len[0]), "intern into a parsed dictionary");
	}
	check_dict_strs(t, d, str, len, n, &buf);
}
