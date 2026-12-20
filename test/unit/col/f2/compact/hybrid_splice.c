/*
 * test/unit/col/f2/compact/hybrid_splice.c - the sections hybrid compaction splices from the parts it passes granules of:
 *   - a dictionary bitset of the skipping indexes in the codes of the union dictionary (a remapped part, a wider dictionary, one too wide to keep);
 *   - a filter of a part whose bits for each key differ from the dominant part's;
 *   - the key marks: none for one granule, for a granule whose key rows the marks cannot order, or for marks that do not ascend;
 *   - the pre-aggregates: a granule over the budget keeps no cells and is flagged SIFT_GDESC_PREAGG_SKIP, a declared cube keeps them;
 *   - the dictionary plan: a string column a cube reads needs the union dictionary, so a plan that cannot build it gives up;
 *   - the key rows of a re-encoded slice the marks cannot order (a NaN, a variant exception), and the pre-aggregate cells rolled back past preagg_off_max.
 * The sources that read sift_limit are included with SIFT_TESTING, so that the test lowers the ceiling.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/compact/hybrid_dict.c"
#include "col/f2/compact/hybrid_encode.c"
#include "col/f2/compact/hybrid_splice.c"
#include "col/f2/preagg/v2_read.c"
#include "col/f2/preagg/v2_join.c"
#include "col/hll.h"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return parent;
}

static SiftPartDict mock_dict;
static bool mock_dom_dict;

const SiftPartDict *
sift_part_dict_load(Relation rel, const SiftPart *part, int col, SiftDictKind kind)
{
	return mock_dom_dict && kind == SIFT_DICT_KIND_STR ? &mock_dict : NULL;
}

const SiftPartDicts *
sift_part_codec_dicts(Relation rel, const SiftPart *part)
{
	return NULL;
}

/* A section of one entry of the given kind and param for col 0 over ngr granules, each present with its payload of plen bytes */
static SiftPartBuf
skip_section(uint8 kind, uint16 param, uint32 ngr, const void *payloads, uint32 plen)
{
	SiftPartBuf s = {0};
	SiftSkipIndexHeader h = {.magic = SIFT_SKIP_MAGIC,.version = SIFT_SKIP_VERSION,.nentries = 1,.ngranules = ngr};
	SiftSkipColDesc d = {.col = 0,.kind = kind,.param = param};
	uint8		flags[8] = {0};

	d.meta_off = sizeof(h) + sizeof(d);
	d.data_off = d.meta_off + MAXALIGN((ngr + 1) * 4 + ngr);
	sift_part_buf_append(&s, &h, sizeof(h));
	sift_part_buf_append(&s, &d, sizeof(d));
	for (uint32 g = 0; g <= ngr; g++)
	{
		uint32		off = g * plen;

		sift_part_buf_append(&s, &off, 4);
	}
	sift_part_buf_append(&s, flags, ngr);
	sift_part_buf_pad8(&s);
	sift_part_buf_append(&s, payloads, (uint64) ngr * plen);
	return s;
}

static const SiftSkipColDesc *
out_desc(const SiftPartBuf *out)
{
	return (const SiftSkipColDesc *) (out->data + sizeof(SiftSkipIndexHeader));
}

static uint64
out_word(const SiftPartBuf *out, uint32 g, uint32 w)
{
	const SiftSkipColDesc *d = out_desc(out);
	const uint32 *off = (const uint32 *) (out->data + d->meta_off);
	uint64		v;

	memcpy(&v, out->data + d->data_off + off[g] + (uint64) w * 8, 8);
	return v;
}

typedef struct SpliceFixture
{
	SiftPartSpec spec;
	SiftCellKind kinds[1];
	SiftHybridIn in[2];
	SiftPart	part;
	SiftHybridCtx hx;
	SiftDictEnc dict;
	SiftDictEnc *dicts[1];
	uint32	   *maps[2];
	uint32		map_n[2];
	bool		ident[2];
	SiftHybridOutGran grans[2];
} SpliceFixture;

static void
fixture(SpliceFixture *f, uint32 union_n)
{
	memset(f, 0, sizeof(*f));
	f->kinds[0] = SIFT_CELL_STR;
	f->spec.ncols = 1;
	f->spec.kinds = f->kinds;
	f->dict.n = union_n;
	f->dicts[0] = &f->dict;
	f->hx.spec = &f->spec;
	f->hx.in = f->in;
	f->hx.ngens = 1;
	f->hx.dp = (SiftHybridDictPlan) {.dicts = f->dicts,.code_map = f->maps,.map_n = f->map_n,.map_identity = f->ident,.ncols = 1,.nparts = 1};
	for (int p = 0; p < 2; p++)
		f->in[p].part = &f->part;
	f->grans[0] = (SiftHybridOutGran) {.is_pass = true,.src_part = 0,.src_g = 0};
	f->grans[1] = (SiftHybridOutGran) {.is_pass = true,.src_part = 0,.src_g = 1};
}

/* The part's dictionary of 4 strings sorts after 2 new ones of the union: its codes move up by 2 */
static void
test_skip_dict_bitset_remapped(void)
{
	SpliceFixture f;
	uint32		map[4] = {2, 3, 4, 5};
	uint64		bits[2] = {UINT64CONST(0x5), UINT64CONST(0x2)};
	SiftPartBuf src = skip_section(SIFT_SKIP_DICT_BITSET, 1, 2, bits, 8);
	SiftPartBuf out = {0};

	fixture(&f, 6);
	f.maps[0] = map;
	f.map_n[0] = 4;
	f.in[0] = (SiftHybridIn) {.part = &f.part,.ngranules = 2,.skip_blob = src.data,.skip_len = src.len};
	SIFT_CHECK(sift_hybrid_splice_skip_index(&f.hx, f.grans, 2, NULL, &out));
	SIFT_CHECKF(out_desc(&out)->param == 1, "a bitset of a 6-string dictionary is 1 word, got %u", out_desc(&out)->param);
	SIFT_CHECKF(out_word(&out, 0, 0) == UINT64CONST(0x14), "codes {0, 2} of the part are {2, 4} of the union, got 0x%llx", (unsigned long long) out_word(&out, 0, 0));
	SIFT_CHECKF(out_word(&out, 1, 0) == UINT64CONST(0x8), "code 1 of the part is 3 of the union, got 0x%llx", (unsigned long long) out_word(&out, 1, 0));
	sift_part_buf_free(&out);

	/* a union of 70 strings: two words, the codes past 64 of the part land in the second */
	fixture(&f, 70);
	map[0] = 66;
	f.maps[0] = map;
	f.map_n[0] = 4;
	f.in[0] = (SiftHybridIn) {.part = &f.part,.ngranules = 2,.skip_blob = src.data,.skip_len = src.len};
	SIFT_CHECK(sift_hybrid_splice_skip_index(&f.hx, f.grans, 2, NULL, &out));
	SIFT_CHECKF(out_desc(&out)->param == 2, "a bitset of a 70-string dictionary is 2 words, got %u", out_desc(&out)->param);
	SIFT_CHECK(out_word(&out, 0, 0) == UINT64CONST(0x10) && out_word(&out, 0, 1) == UINT64CONST(0x4));
	sift_part_buf_free(&out);

	/* a union past SIFT_SKIP_DICT_MAX keeps no bitset: the only entry goes, so no section */
	fixture(&f, SIFT_SKIP_DICT_MAX + 1);
	f.maps[0] = map;
	f.map_n[0] = 4;
	f.in[0] = (SiftHybridIn) {.part = &f.part,.ngranules = 2,.skip_blob = src.data,.skip_len = src.len};
	SIFT_CHECKF(!sift_hybrid_splice_skip_index(&f.hx, f.grans, 2, NULL, &out), "a dictionary too wide for a bitset keeps none");
	sift_part_buf_free(&src);
	pgshim_reset();
}

/* A filter of a part built with other bits for each key than the dominant part's still reads: its blocks are its bytes */
static void
test_skip_filter_other_param(void)
{
	SpliceFixture f;
	uint8		dom_pay[2][SIFT_SBBF_BLOCK_BYTES],
				other_pay[1][SIFT_SBBF_BLOCK_BYTES];
	SiftPartBuf dom,
				other,
				out = {0};
	const uint32 *off;

	memset(dom_pay, 0x11, sizeof(dom_pay));
	memset(other_pay, 0x77, sizeof(other_pay));
	dom = skip_section(SIFT_SKIP_BLOOM_SB, 10, 2, dom_pay, SIFT_SBBF_BLOCK_BYTES);
	other = skip_section(SIFT_SKIP_BLOOM_SB, 8, 1, other_pay, SIFT_SBBF_BLOCK_BYTES);
	fixture(&f, 0);
	f.hx.ngens = 2;
	f.in[0] = (SiftHybridIn) {.part = &f.part,.ngranules = 2,.skip_blob = dom.data,.skip_len = dom.len};
	f.in[1] = (SiftHybridIn) {.part = &f.part,.ngranules = 1,.skip_blob = other.data,.skip_len = other.len};
	f.grans[1] = (SiftHybridOutGran) {.is_pass = true,.src_part = 1,.src_g = 0};
	SIFT_CHECK(sift_hybrid_splice_skip_index(&f.hx, f.grans, 2, NULL, &out));
	off = (const uint32 *) (out.data + out_desc(&out)->meta_off);
	SIFT_CHECKF(((const uint8 *) (off + 3))[1] == SIFT_SKIP_GRAN_PRESENT && off[2] - off[1] == SIFT_SBBF_BLOCK_BYTES &&
				(uint8) out.data[out_desc(&out)->data_off + off[1]] == 0x77,
				"the filter of the part of param 8 is kept for its granule");
	sift_part_buf_free(&out);
	sift_part_buf_free(&dom);
	sift_part_buf_free(&other);
	pgshim_reset();
}

/* A section whose header counts more descriptors than it holds splices none of them */
static void
test_skip_truncated_descs(void)
{
	SpliceFixture f;
	uint32		map[4] = {0, 1, 2, 3};
	uint64		bits[2] = {UINT64CONST(0x1), UINT64CONST(0x2)};
	SiftPartBuf src = skip_section(SIFT_SKIP_DICT_BITSET, 1, 2, bits, 8);
	const Size	len = sizeof(SiftSkipIndexHeader) + sizeof(SiftSkipColDesc);
	char	   *cut = memcpy(palloc(len), src.data, len);
	SiftPartBuf out = {0};

	((SiftSkipIndexHeader *) cut)->nentries = 64;
	fixture(&f, 4);
	f.maps[0] = map;
	f.map_n[0] = 4;
	f.in[0] = (SiftHybridIn) {.part = &f.part,.ngranules = 2,.skip_blob = cut,.skip_len = len};
	SIFT_CHECKF(!sift_hybrid_splice_skip_index(&f.hx, f.grans, 2, NULL, &out), "a header of 64 descriptors in the room of one is not read past its section");
	pfree(cut);
	sift_part_buf_free(&src);
	pgshim_reset();
}

static void
put_key(uint8 *k, int64 v)
{
	memset(k, 0, SIFT_KEY_BYTES_MAX);
	k[0] = 1;
	for (int b = 0; b < 8; b++)
		k[1 + b] = (uint8) (((uint64) v ^ (UINT64CONST(1) << 63)) >> (56 - 8 * b));
}

static void
test_key_marks(void)
{
	SpliceFixture f;
	uint64		len = 0;
	void	   *m;

	fixture(&f, 0);
	f.hx.km_spec = (SiftKeySpec) {.ncols = 1,.key_bytes = 16,.cols = {{.kind = SIFT_KK_INT8}}};
	SIFT_CHECK(sift_key_spec_valid(&f.hx.km_spec));
	f.grans[0] = (SiftHybridOutGran) {.is_pass = false};
	f.grans[1] = (SiftHybridOutGran) {.is_pass = false};
	put_key(f.grans[0].key_lo, 1);
	put_key(f.grans[0].key_hi, 5);
	put_key(f.grans[1].key_lo, 6);
	put_key(f.grans[1].key_hi, 9);
	m = sift_hybrid_splice_marks(&f.hx, f.grans, 2, &len);
	SIFT_CHECKF(m != NULL && len == sizeof(SiftKeyMarksHdr) + 2 * 2 * 16, "ascending marks of two granules are kept");
	SIFT_CHECKF(sift_hybrid_splice_marks(&f.hx, f.grans, 1, &len) == NULL, "one granule has no marks");
	f.grans[1].km_broken = true;
	SIFT_CHECKF(sift_hybrid_splice_marks(&f.hx, f.grans, 2, &len) == NULL, "a NaN or exception key row leaves no marks");
	f.grans[1].km_broken = false;
	put_key(f.grans[1].key_lo, 3);
	SIFT_CHECKF(sift_hybrid_splice_marks(&f.hx, f.grans, 2, &len) == NULL, "marks that do not ascend are not written");
	pgshim_reset();
}

static bool
unpack_preagg_gran(const void *sec, uint64 len, const SiftPreaggCubeDesc *cd, uint32 g, void **cells, uint32 *ncells)
{
	const uint32 *pf = (const uint32 *) ((const char *) sec + cd->gran_dir_off);
	const char *wire = (const char *) sec + cd->cells_off + pf[g];
	uint64		wlen = pf[g + 1] - pf[g];
	SiftPartBuf buf = {0};
	bool		ok = sift_preagg_wire_layout_buf(sec, len) == SIFT_PAG_WIRE_SOA ?
		sift_preagg_soa_gran_unpack_into(cd, wire, wlen, &buf, ncells) :
		sift_preagg_gran_unpack_into(cd, wire, wlen, &buf, ncells);

	*cells = buf.data;
	return ok;
}

/* The one-granule section of a cube of one integer dimension and one sum over n rows of n groups */
static void *
rew_section(const SiftPreaggPlan *plan, int n, uint64 *len)
{
	int64		dim[64],
				meas[64];
	SiftColIn	cols[2] = {{.kind = SIFT_CELL_INT,.i = dim}, {.kind = SIFT_CELL_INT,.i = meas}};
	SiftPreaggBuild *pa = sift_preagg_v2_begin(plan, 1, NULL);

	for (int r = 0; r < n; r++)
	{
		dim[r] = r;
		meas[r] = r * 3;
	}
	SIFT_CHECK(sift_preagg_v2_add_granule(pa, 0, cols, n, NULL, 1 << 20));
	return sift_preagg_v2_finish(pa, len);
}

static void
test_preagg_budget(void)
{
	SpliceFixture f;
	SiftGranuleDesc dir[2] = {{.data_len = 100}, {.data_len = 100}};
	uint64		len = 0;
	const SiftPreaggSecHdr *h;
	const uint32 *first;
	void	   *out;

	fixture(&f, 0);
	f.hx.pa_plan = (SiftPreaggPlan) {.ncubes = 1,.ncols = 2};
	f.hx.pa_plan.cube[0] = (SiftPreaggCubeDesc) {.ndims = 1,.nmeasures = 1,.max_groups_per_gran = 64};
	f.hx.pa_plan.cube[0].dim_kind[0] = SIFT_PDIM_INT64;
	f.hx.pa_plan.cube[0].meas_leaf[0] = 1;
	f.hx.pa_plan.cube[0].meas_kind[0] = SIFT_PMEAS_INT64;
	f.hx.has_preagg = true;
	for (int g = 0; g < 2; g++)
		f.grans[g] = (SiftHybridOutGran) {.rew_pa_sec = rew_section(&f.hx.pa_plan, 40, &len),.rew_pa_len = len};

	/* 40 cells for 100 bytes of a granule and no slack: over the budget, both granules keep none */
	out = sift_hybrid_splice_preagg(&f.hx, f.grans, 2, dir, &len);
	h = out;
	first = (const uint32 *) ((const char *) out + ((const SiftPreaggCubeDesc *) ((const char *) out + h->cubes_off))->gran_dir_off);
	SIFT_CHECKF(first[2] == 0 && (dir[0].flags & SIFT_GDESC_PREAGG_SKIP) && (dir[1].flags & SIFT_GDESC_PREAGG_SKIP),
				"cells past the budget are rolled back and the granules flagged (cells %u)", first[2]);

	/* a declared cube has no budget: both keep their 40 cells */
	dir[0].flags = dir[1].flags = 0;
	f.hx.pa_plan.exempt = 1;
	out = sift_hybrid_splice_preagg(&f.hx, f.grans, 2, dir, &len);
	h = out;
	{
		const SiftPreaggCubeDesc *cd = (const SiftPreaggCubeDesc *) ((const char *) out + h->cubes_off);
		void	   *c0 = NULL, *c1 = NULL;
		uint32		n0 = 0, n1 = 0;

		SIFT_CHECK(unpack_preagg_gran(out, len, cd, 0, &c0, &n0));
		SIFT_CHECK(unpack_preagg_gran(out, len, cd, 1, &c1, &n1));
		SIFT_CHECKF(n0 == 40 && n1 == 40 && !(dir[0].flags & SIFT_GDESC_PREAGG_SKIP), "a declared cube keeps its cells (%u, %u)", n0, n1);
		pfree(c0);
		pfree(c1);
	}

	/* past preagg_off_max even a declared cube's cells are rolled back: the granule directory would start past the ceiling */
	dir[0].flags = dir[1].flags = 0;
	sift_limit_eff[SIFT_LIM_preagg_off_max] = sizeof(SiftPreaggSecHdr);
	out = sift_hybrid_splice_preagg(&f.hx, f.grans, 2, dir, &len);
	h = out;
	first = (const uint32 *) ((const char *) out + ((const SiftPreaggCubeDesc *) ((const char *) out + h->cubes_off))->gran_dir_off);
	SIFT_CHECKF(first[2] == 0 && (dir[0].flags & SIFT_GDESC_PREAGG_SKIP) && (dir[1].flags & SIFT_GDESC_PREAGG_SKIP),
				"cells past preagg_off_max are rolled back and the granules flagged (cells %u)", first[2]);
	sift_limit_eff[SIFT_LIM_preagg_off_max] = SIFT_PREAGG_MAX_OFF;
	pgshim_reset();
}

/* The ceilings of sift_preagg_v2_cells_fit: the count of cells in 32 bits, the stream of distinct values and the directory of the last cube under preagg_off_max */
static void
test_preagg_cells_fit(void)
{
	SiftPartBuf cells[2] = {{.len = 64}, {.len = 64}},
				dist = {.len = 16};
	const uint64 dir_last = sizeof(SiftPreaggSecHdr) + 2 * sizeof(SiftPreaggCubeDesc) + MAXALIGN(3 * sizeof(uint32)) + 64;

	SIFT_CHECK(sift_preagg_v2_cells_fit(2, (SiftPreaggCubeDesc[2]) {{0}}, 2, cells, &dist, 8));
	SIFT_CHECKF(!sift_preagg_v2_cells_fit(2, (SiftPreaggCubeDesc[2]) {{0}}, 2, cells, &dist, (uint64) PG_UINT32_MAX + 1), "more cells than 32 bits count do not fit");
	sift_limit_eff[SIFT_LIM_preagg_off_max] = 15;
	SIFT_CHECKF(!sift_preagg_v2_cells_fit(1, (SiftPreaggCubeDesc[1]) {{0}}, 2, cells, &dist, 8), "a stream of distinct values past the ceiling does not fit");
	sift_limit_eff[SIFT_LIM_preagg_off_max] = dir_last;
	SIFT_CHECKF(sift_preagg_v2_cells_fit(2, (SiftPreaggCubeDesc[2]) {{0}}, 2, cells, &dist, 8), "the directory of the last cube at the ceiling fits");
	cells[0].len++;
	SIFT_CHECKF(!sift_preagg_v2_cells_fit(2, (SiftPreaggCubeDesc[2]) {{0}}, 2, cells, &dist, 8), "the directory of the last cube a byte past the ceiling does not fit");
	sift_limit_eff[SIFT_LIM_preagg_off_max] = SIFT_PREAGG_MAX_OFF;
}

/* A slice of a float key column: a NaN, not a NULL, leaves it unorderable, as does a variant exception tag of any key column */
static void
test_key_rows_unorderable(void)
{
	SpliceFixture f;
	const uint16 sort_cols[1] = {0};
	double		fv[3] = {1.0, 2.0, 3.0};
	bool		nulls[3] = {false, false, false};
	int64		iv[3] = {1, 2, 3};
	uint8		tags[3] = {0, 0, 0};
	SiftColIn	fcol = {.kind = SIFT_CELL_F8,.f = fv,.isnull = nulls},
				icol = {.kind = SIFT_CELL_INT,.i = iv,.tag = tags};

	fixture(&f, 0);
	f.spec.nsort = 1;
	f.spec.sort_cols = sort_cols;
	f.hx.km_spec = (SiftKeySpec) {.ncols = 1,.key_bytes = 16,.cols = {{.kind = SIFT_KK_FLOAT8}}};
	SIFT_CHECKF(!key_rows_unorderable(&f.hx, &fcol, 3), "finite floats are ordered");
	fv[1] = NAN;
	SIFT_CHECKF(key_rows_unorderable(&f.hx, &fcol, 3), "a NaN key row is not ordered");
	SIFT_CHECKF(!key_rows_unorderable(&f.hx, &fcol, 1), "the rows before the NaN are ordered");
	nulls[1] = true;
	SIFT_CHECKF(!key_rows_unorderable(&f.hx, &fcol, 3), "a NULL row whose float slot holds a NaN is ordered");
	f.hx.km_spec.cols[0].kind = SIFT_KK_INT8;
	SIFT_CHECKF(!key_rows_unorderable(&f.hx, &icol, 3), "integers without tags are ordered");
	tags[2] = 1;
	SIFT_CHECKF(key_rows_unorderable(&f.hx, &icol, 3), "a key row with a variant exception tag is not ordered");
	f.hx.km_spec.ncols = 0;
	SIFT_CHECKF(!key_rows_unorderable(&f.hx, &icol, 3), "with no key marks nothing is unorderable");
	pgshim_reset();
}

/* A cube reads the codes of string column 0; a rewritten row's string is too long for the union dictionary, which is then dropped */
static void
test_dict_plan_preagg_needs_union(void)
{
	SpliceFixture f;
	SiftHybEpochs he = {0};
	SiftHybEpochInfo item = {0};
	SiftRowBuf	rb = {0};
	char		longstr[1100];
	const char *svals[1] = {longstr};
	const char **scol[1] = {svals};
	uint32		lens[1] = {sizeof(longstr)};
	uint32	   *lcol[1] = {lens};
	bool		nulls[1] = {false};
	bool	   *ncol[1] = {nulls};
	bool		has_pass[1] = {false};
	uint32		doff[2] = {0, 1};
	char		dbytes[1] = {'a'};

	memset(longstr, 'x', sizeof(longstr));
	mock_dict = (SiftPartDict) {.col = 0,.kind = SIFT_DICT_KIND_STR,.n = 1,.off = doff,.bytes = dbytes};
	mock_dom_dict = true;
	rb = (SiftRowBuf) {.ncols = 1,.n = 1,.s = scol,.slen = lcol,.isnull = ncol};
	item.rb = &rb;
	he.items = &item;
	he.nbuckets = 1;

	fixture(&f, 0);
	f.in[0].d.nrows = 10;
	SIFT_CHECKF(sift_hybrid_build_dict_plan(&f.hx, &he, false, has_pass) && f.hx.dp.dicts[0] == NULL,
				"with no cube on the column the plan drops the union dictionary and goes on");
	fixture(&f, 0);
	f.in[0].d.nrows = 10;
	f.hx.has_preagg = true;
	f.hx.pa_plan.ncubes = 1;
	f.hx.pa_plan.cube[0] = (SiftPreaggCubeDesc) {.ndims = 1};
	f.hx.pa_plan.cube[0].dim_kind[0] = SIFT_PDIM_DICT32;
	SIFT_CHECKF(!sift_hybrid_build_dict_plan(&f.hx, &he, false, has_pass), "a cube that reads the codes needs the union dictionary: the plan gives up");
	mock_dom_dict = false;
	pgshim_reset();
}

static void
test_hll_dict_plan(void)
{
	SpliceFixture f;
	const char *strings[] = {"b", "a", "b"};
	const char **values[] = {strings};
	uint32		lens[] = {1, 1, 1}, *lengths[] = {lens};
	bool		nulls[] = {false, false, false}, *isnull[] = {nulls};
	SiftRowBuf rb = {.ncols = 1,.n = lengthof(strings),.s = values,.slen = lengths,.isnull = isnull};
	SiftHybEpochInfo item = {.rb = &rb};
	SiftHybEpochs he = {.items = &item,.nbuckets = 1};
	const bool	has_pass[] = {false};
	SiftColIn col = {.kind = SIFT_CELL_STR,.s = strings,.slen = lens};
	SiftPreaggBuild *build;
	SiftHll direct;
	StringInfoData wire;
	uint64		len;
	void	   *sec;
	const SiftPreaggSecHdr *hdr;
	const SiftPreaggCubeDesc *cube;
	const SiftPreaggSketchRef *ref;

	fixture(&f, 0);
	f.in[0].d.nrows = 64;
	f.hx.has_preagg = true;
	f.hx.pa_plan = (SiftPreaggPlan) {.ncubes = 1,.ncols = 1,.exempt = 1};
	f.hx.pa_plan.cube[0] = (SiftPreaggCubeDesc) {.nsketches = 1,.max_groups_per_gran = 1};
	f.hx.pa_plan.sketches[0][0] = (SiftPreaggSketchSpec) {.leaf = 0,.kind = SIFT_PSK_HLL_BYTES};
	SIFT_CHECK(sift_hybrid_build_dict_plan(&f.hx, &he, false, has_pass));
	SIFT_CHECK(f.hx.dp.dicts[0] != NULL);
	col.dcode = sift_hybrid_encode_col_dcodes(f.hx.dp.dicts[0], &col, lengthof(strings));
	SIFT_CHECK(col.dcode != NULL);
	build = sift_preagg_v2_begin(&f.hx.pa_plan, 1, NULL);
	SIFT_CHECK(sift_preagg_v2_add_granule(build, 0, &col, lengthof(strings), (const SiftDictEnc *const *) f.hx.dp.dicts, 0));
	sec = sift_preagg_v2_finish(build, &len);
	hdr = sec;
	cube = (const SiftPreaggCubeDesc *) ((const char *) sec + hdr->cubes_off);
	{
		void	   *cells = NULL;
		uint32		nc = 0;

		SIFT_CHECK(unpack_preagg_gran(sec, len, cube, 0, &cells, &nc) && nc == 1);
		ref = sift_pag_sketch(cube, sift_pag_group(cube, cells, 0), 0);
		sift_hll_init(&direct, CurrentMemoryContext);
		initStringInfo(&wire);
		sift_hll_add(&direct, sift_hll_hash_bytes("a", 1));
		sift_hll_add(&direct, sift_hll_hash_bytes("b", 1));
		SIFT_CHECK(sift_hll_encode(&direct, &wire));
		SIFT_CHECK(ref->len == wire.len && memcmp((const char *) sec + hdr->dist_off + ref->off, wire.data, ref->len) == 0);
		pfree(cells);
	}
	pgshim_reset();
}

/* Spliced SEC_COL_STATS scales pass-through bytes/chunks, adds exact rewritten granules, and sets ALL_NULL and NDV_EXACT. */
static void
test_col_stats_splice(void)
{
	SpliceFixture f;
	SiftCellKind kinds[3] = {SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CELL_INT};
	SiftDictEnc *dicts[3] = {NULL, NULL, NULL};
	SiftDictEnc dict1 = {.n = 7};
	uint32	   *maps[6] = {NULL};
	uint32		map_n[6] = {0};
	bool		ident[6] = {false};
	SiftZone	pass_zones[3 * 4] = {0};
	SiftZone	rew_zones[3] = {0};
	char		rew_rec[sizeof(SiftGranuleHeader) + 4 * sizeof(SiftChunkRef)] = {0};
	SiftGranuleHeader *gh = (SiftGranuleHeader *) rew_rec;
	SiftColStatsBuilder *csb;
	void	   *cs_blob;
	uint64		cs_len = 0,
				out_len = 0;
	void	   *out_sec;
	SiftColStats cs;
	SiftPartColStat st0,
				st1,
				st2;

	memset(&f, 0, sizeof(f));
	f.spec.ncols = 3;
	f.spec.kinds = kinds;
	dicts[1] = &dict1;
	f.hx.spec = &f.spec;
	f.hx.in = f.in;
	f.hx.ngens = 1;
	f.hx.dp = (SiftHybridDictPlan) {.dicts = dicts,.code_map = maps,.map_n = map_n,.map_identity = ident,.ncols = 3,.nparts = 1};

	/* Input part 0: 4 granules; only 1 granule (g=2) passes through. */
	csb = sift_col_stats_begin(3);
	for (uint32 g = 0; g < 4; g++)
	{
		sift_col_stats_granule(csb, 0, 100, 10, 400, SIFT_CENC_INT_DELTA, 1);
		sift_col_stats_granule(csb, 1, 100, 0, 800, SIFT_CENC_DICT_CODE, 4);
		sift_col_stats_granule(csb, 2, 100, 100, 40, SIFT_CENC_ALL_NULL, 0);
	}
	sift_ndv_add_i64(sift_col_stats_ndv(csb, 0), 42);
	sift_col_stats_set_ndv_exact(csb, 1, 7);
	cs_blob = sift_col_stats_finish(csb, 4, &cs_len);

	pass_zones[0 * 4 + 2].nnull = 10;
	pass_zones[1 * 4 + 2].nnull = 0;
	pass_zones[2 * 4 + 2].nnull = 100;
	f.in[0] = (SiftHybridIn) {.part = &f.part,.ngranules = 4,.zones = pass_zones,.cs_blob = cs_blob,.cs_len = cs_len};

	/* Rewritten granule: 50 rows, col 2 still all-null. */
	gh->magic = SIFT_GRANULE_MAGIC;
	gh->nrows = 50;
	gh->nchunks = 4;
	gh->chunks[1] = (SiftChunkRef) {.len = 150,.enc = SIFT_CENC_INT_FOR};
	gh->chunks[2] = (SiftChunkRef) {.len = 250,.enc = SIFT_CENC_DICT_CODE};
	gh->chunks[3] = (SiftChunkRef) {.len = 20,.enc = SIFT_CENC_ALL_NULL};
	rew_zones[0].nnull = 5;
	rew_zones[1].nnull = 0;
	rew_zones[2].nnull = 50;

	f.grans[0] = (SiftHybridOutGran) {.is_pass = true,.src_part = 0,.src_g = 2,.gd = {.nrows = 100}};
	f.grans[1] = (SiftHybridOutGran) {.is_pass = false,.gd = {.nrows = 50},.rec = rew_rec,.zones = rew_zones};

	out_sec = sift_hybrid_splice_col_stats(&f.hx, f.grans, 2, &out_len);
	SIFT_CHECKF(sift_col_stats_open(out_sec, out_len, 3, 2, &cs) == NULL, "spliced col_stats opens");
	st0 = sift_col_stats_get(&cs, 0);
	st1 = sift_col_stats_get(&cs, 1);
	st2 = sift_col_stats_get(&cs, 2);

	/* Pass-through scaled by 1/4: col0 = 400 + 150 = 550, col1 = 800 + 250 = 1050, col2 = 40 + 20 = 60. */
	SIFT_CHECKF(st0.total_bytes == 550 && st0.chunks[1] == 2 && !(st0.flags & (SIFT_COLSTAT_ALL_NULL | SIFT_COLSTAT_NDV_EXACT)),
				"col0 bytes=%llu delta_chunks=%u flags=%u", (unsigned long long) st0.total_bytes, st0.chunks[1], st0.flags);
	SIFT_CHECKF(st1.total_bytes == 1050 && st1.chunks[4] == 2 && st1.est_ndv == 7 && (st1.flags & SIFT_COLSTAT_NDV_EXACT),
				"col1 bytes=%llu coded_chunks=%u ndv=%u flags=%u", (unsigned long long) st1.total_bytes, st1.chunks[4], st1.est_ndv, st1.flags);
	SIFT_CHECKF(st2.total_bytes == 60 && st2.chunks[0] == 2 && st2.est_ndv == 0 && (st2.flags & SIFT_COLSTAT_ALL_NULL),
				"col2 bytes=%llu const_chunks=%u ndv=%u flags=%u", (unsigned long long) st2.total_bytes, st2.chunks[0], st2.est_ndv, st2.flags);
	SIFT_CHECK(sift_col_stats_nulls(&cs, 0) == 15 && sift_col_stats_nulls(&cs, 2) == 150);
	pgshim_reset();
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_preagg_off_max] = SIFT_PREAGG_MAX_OFF;
	sift_limit_eff[SIFT_LIM_skip_off_max] = SIFT_SKIP_MAX_OFF;
	test_skip_dict_bitset_remapped();
	test_skip_filter_other_param();
	test_skip_truncated_descs();
	test_key_marks();
	test_preagg_budget();
	test_preagg_cells_fit();
	test_key_rows_unorderable();
	test_dict_plan_preagg_needs_union();
	test_hll_dict_plan();
	test_col_stats_splice();
	return sift_check_summary();
}
