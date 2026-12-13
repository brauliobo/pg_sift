/*
 * col/am/options.c - the reloptions of a column index: the validators of each option,
 * the registration of the options, how an index reads them and the
 * checks of an ALTER of them
 */
#include "postgres.h"
#include "access/reloptions.h"
#include "catalog/index.h"
#include "catalog/pg_class.h"
#include "commands/defrem.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"
#include "utils/varlena.h"
#include "core/maint/options.h"
#include "core/shm/dsmreg.h"
#include "col/f1/point.h"
#include "col/hll.h"
#include "col/kll.h"
#include "col/f1/colspool.h"
#include "col/f1/gorder/gorder.h"
#include "col/f1/setsum.h"
#include "col/f1/seg/seg.h"
#include "col/api/ident.h"
#include "col/f1/am.h"
#include "col/f1/build.h"
#include "col/am/int.h"
#include "col/f1/conn/conn.h"
#include "col/f2/compact/epoch.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/lookup/decl.h"
#include "col/scope/scope.h"
#include "col/shred/shred.h"
#include "core/cmp.h"
#include "core/f2/io_stream.h"
#include "core/f1/lane.h"
#include "core/f2/meta.h"
#include "core/limits.h"
#include "core/ops.h"

int			sift_col_unit_rows = 0;

/*
 * col/am/am.c - the sift_col index access method: handler, options, the per-relation leaf list, tuple to row conversion and
 * aminsert. The build is in col/f1/build/build.c, VACUUM and maintenance in col/f1/maint/maint.c, the read side in col/f1/scan/scan.c.
 */

static relopt_kind col_relopt_kind;

/* Every entry of the option is a policy, optionally prefixed by "column =" */
void
sift_col_validate_compression(const char *value)
{
	const char *err = sift_cc_policy_validate_list(value);

	if (err)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid compression option \"%s\": %s", value, err)));
}

/* 'a, b': the names of the text, varchar and uuid columns a tuple scan returns; r NULL: just the syntax. Empty or 'off': none */
const char *
am_return_walk(const char *opt, SiftColRel *r, TupleDesc desc)
{
	const char *p = opt;

	while (isspace((unsigned char) *p))
		p++;
	if (*p == '\0' || strcmp(p, "off") == 0)
		return NULL;
	for (;;)
	{
		char	   *name = sift_ident_take(&p, ",");
		int			a = 0;

		if (*name == '\0')
			return "empty column name";
		if (r != NULL)
		{
			for (int i = 1; i <= r->natts && a == 0; i++)
				if (strcmp(NameStr(TupleDescAttr(desc, i - 1)->attname), name) == 0)
					a = i;
			if (a == 0)
				return psprintf("\"%s\" is not a column of the index", name);
			if (!sift_col_returns_str(desc, a, r->nleaves[a], r->json[a]) && !(r->nleaves[a] == 1 && !r->json[a] && sift_col_type_of_oid(getBaseType(TupleDescAttr(desc, a - 1)->atttypid)) == SIFT_COLT_OTHER))
				return "not a text, varchar, uuid or opaque-type column";
			r->ret[a] = true;
		}
		if (*p == '\0')
			return NULL;
		p++;
	}
}

static void
sift_col_validate_key_columns(const char *value)
{
	const char *err;

	/* the validator also checks the default, which is NULL: the option is not set until CREATE INDEX chooses it */
	if (value == NULL)
		return;
	err = sift_cset_keys_syntax(value);

	if (err)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid key_columns option \"%s\": %s", value, err)));
}

/* The option that is not valid, with its value and what is wrong: one text for the check of the value and for the use of it */
void
sift_col_option_error(const char *option, const char *value, const char *err)
{
	ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid %s option \"%s\": %s", option, value, err)));
}

/* An option whose value is a list with its own syntax checker: the error names the option and what is wrong */
#define SYNTAX_VALIDATOR(option, check) \
void \
sift_col_validate_##option(const char *value) \
{ \
	const char *err = check; \
\
	if (err) \
		sift_col_option_error(#option, value, err); \
}

/* 'auto' or 'auto: a, b' stands for the columns the build chooses: the rest is a list of columns */
static const char *
order_array_syntax(const char *value)
{
	bool		autolist;

	return sift_crun_syntax(sift_cpagg_auto_list(value, &autolist));
}

static const char *
preagg_syntax(const char *value)
{
	SiftPreaggDecl decl;
	bool		off;

	return sift_preagg_decl_parse(value, NULL, false, &decl, &off) == NULL ? NULL : sift_cpagg_syntax(value);
}

SYNTAX_VALIDATOR(preagg, preagg_syntax(value))
SYNTAX_VALIDATOR(rollup, sift_cpagg_rollup_syntax(value))
SYNTAX_VALIDATOR(rollup_dims, sift_cpagg_rows_syntax(value))
SYNTAX_VALIDATOR(rollup_leaves, sift_cpagg_rollup_syntax(value))
SYNTAX_VALIDATOR(rollup_columns, sift_cpagg_rows_syntax(value))
SYNTAX_VALIDATOR(calendar_columns, sift_cpagg_calendar_syntax(value))
SYNTAX_VALIDATOR(return_columns, am_return_walk(value, NULL, NULL))
SYNTAX_VALIDATOR(order_array_group, order_array_syntax(value))
SYNTAX_VALIDATOR(order_layout, sift_cgord_layout_parse(value, NULL, NULL, NULL))
SYNTAX_VALIDATOR(order_array_columns, order_array_syntax(value))
SYNTAX_VALIDATOR(hll_columns, sift_hll_syntax(value))
void
sift_col_validate_sketches(const char *value)
{
	SiftKllSpecCol cols[2 * SIFT_KLL_COLUMNS_PER_PART];

	if (value != NULL)
		(void) sift_col_sketch_columns(value, cols);
}
static void
validate_paths(const char *value)
{
	const char *spec = value;
	char	   *stripped;

	if (value == NULL || value[0] == '\0' || strcmp(value, "auto") == 0)
		return;
	if (strncmp(value, "auto:", 5) == 0)
	{
		spec = value + 5 + strspn(value + 5, " ");
		if (*spec == '\0')
			return;
	}
	stripped = sift_col_shred_strip_image_marks(spec);
	(void) sift_shred_spec_parse_one_level(stripped);
	pfree(stripped);
}
SYNTAX_VALIDATOR(time_slice, sift_epoch_parse(value, NULL, NULL))
SYNTAX_VALIDATOR(buckets, sift_preagg_buckets_parse(value, NULL, false, &(SiftPreaggDecl) {0}))
SYNTAX_VALIDATOR(count_columns, sift_cpoint_syntax(value))
SYNTAX_VALIDATOR(point_tid_columns, sift_cpoint_syntax(value))

/* one column name, or off or auto */
static const char *
row_key_syntax(const char *value)
{
	const char *p = value;

	pfree(sift_ident_take(&p, ",;"));
	return *p == '\0' ? NULL : "a single column: a composite key is not supported";
}

SYNTAX_VALIDATOR(track_changes, row_key_syntax(value))

SYNTAX_VALIDATOR(skip_index, sift_skip_index_syntax(value))

/* 'fk -> parent(key)', or empty or off: the names are resolved where the connection is made (col/f1/conn/decl.c) */
static const char *
connect_syntax(const char *value)
{
	const char *err = NULL;

	if (value[0] == '\0' || strcmp(value, "off") == 0 || strcmp(value, "auto") == 0 || strcmp(value, "auto:") == 0)
		return NULL;
	return sift_conn_parse(value, &err) ? NULL : err;
}

SYNTAX_VALIDATOR(connect, connect_syntax(value))

/* 'key_name: fk -> relation(member, scope_key)', or empty or off: the names are resolved where the declaration is made (col/scope/decl.c) */
static const char *
scope_syntax(const char *value)
{
	const char *err = NULL;

	if (value[0] == '\0' || strcmp(value, "off") == 0)
		return NULL;
	return sift_scope_parse(value, &err) ? NULL : err;
}

SYNTAX_VALIDATOR(scope, scope_syntax(value))
/* A restore can create the index before restoring the recipe registry; sift.projection_status resolves the names. */
static const char *
projection_syntax(const char *value)
{
	for (const char *p = value; *p; p += strspn(p, " "))
	{
		size_t		n = strspn(p, "abcdefghijklmnopqrstuvwxyz0123456789_$");

		if (n == 0 || isdigit((unsigned char) *p) || (p[n] != '\0' && p[n] != ','))
			return "a list of projection names (lower case letters, digits, _ and $) separated by commas";
		p += n + (p[n] == ',');
	}
	return NULL;
}

SYNTAX_VALIDATOR(projection, projection_syntax(value))

/* one to SIFT_KEY_ORDER_MAX columns ('group, key' for two), each ordered as ORDER BY says: the names themselves are checked where the options they stand for are */
static const char *
key_order_syntax(const char *value)
{
	SiftKeyOrderItem items[SIFT_KEY_ORDER_MAX];
	int			n;

	if (value[0] == '\0' || strcmp(value, "off") == 0 || strcmp(value, "auto") == 0)
		return NULL;
	return sift_key_order_parse(strncmp(value, "auto:", 5) == 0 ? value + 5 : value, items, &n, false);
}

SYNTAX_VALIDATOR(key_order, key_order_syntax(value))

static relopt_enum_elt_def array_lengths_names[] = {
	{"auto", SIFT_COL_ARRLEN_AUTO},
	{"on", SIFT_COL_ARRLEN_ON},
	{"true", SIFT_COL_ARRLEN_ON},
	{"off", SIFT_COL_ARRLEN_OFF},
	{"false", SIFT_COL_ARRLEN_OFF},
	{(const char *) NULL}
};

static relopt_enum_elt_def dict_lookup_names[] = {
	{"auto", SIFT_COL_DICT_AUTO},
	{"on", SIFT_COL_DICT_ON},
	{"true", SIFT_COL_DICT_ON},
	{"off", SIFT_COL_DICT_OFF},
	{"false", SIFT_COL_DICT_OFF},
	{(const char *) NULL}
};

/* the order of the strings of a text block: the collation of the column, as the b-tree of the column compares (varstr_cmp ends a tie by the bytes of a deterministic one) */
static int
gord_strcmp(const char *a, uint32 la, const char *b, uint32 lb, uint32 collid)
{
	return varstr_cmp(a, (int) la, b, (int) lb, (Oid) collid);
}

void
sift_col_init(void)
{
	sift_col_stmt_loaded();
	sift_col_am_init();
	sift_col_executor_init();
	DefineCustomBoolVariable("sift.enable_col_scan",
							 "Lets the planner use a sift_col index with the sift.col_*_ops operator classes as a bitmap index scan.",
							 "On by default: the planner chooses it by cost against the b-trees and the sequential scan; off keeps the aggregate scans of SiftAgg only, see docs/COL-SCAN.md.",
							 &sift_enable_col_scan, true, PGC_USERSET, 0, NULL, NULL, NULL);
	sift_col_scan_init();
	sift_cgord_strcmp = gord_strcmp;
	sift_cseg_probe_init();
#ifdef SIFT_TESTING
	DefineCustomBoolVariable("sift.agg_scope",
							 "A scan of an index with the option scope answers the rows of a scope key (a join to its scope relation, or IN, EXISTS over it, by that key) from the scope segments of the index.",
							 "Off: the planner does not recognise the scope forms, and a scan that carries one reads the entity path (the join as written).",
							 &sift_agg_scope, true, PGC_USERSET, 0, NULL, NULL, NULL);
#endif
	sift_col_build_define_gucs();
#ifdef SIFT_TESTING
	sift_col_test_gucs();
#endif
	col_relopt_kind = add_reloption_kind();

	sift_maint_register_options(col_relopt_kind);
	add_int_reloption(col_relopt_kind, "compact_l0_threshold", "L0 parts before compaction", -1, -1, INT_MAX, ShareUpdateExclusiveLock);
	add_real_reloption(col_relopt_kind, "dead_scale_factor", "Dead row fraction for rewrite", -1, -1, 1, ShareUpdateExclusiveLock);
	add_int_reloption(col_relopt_kind, "write_buffer_limit",
					  "Format 1 only (deprecated in 6.0; automatic in Format 2.0): Write buffer size in kB before it is sealed for promotion",
					  SIFT_DEFAULT_WRITE_BUFFER_LIMIT, 64, 1048576, ShareUpdateExclusiveLock);
	add_int_reloption(col_relopt_kind, "dead_rewrite_pct",
					  "Percent of dead rows above which maintenance rewrites a lone segment to drop them (0 when the scans of its dirty units cost more than the rewrite, 100 never)",
					  SIFT_COL_DEAD_AUTO, 0, 100, ShareUpdateExclusiveLock);
	add_bool_reloption(col_relopt_kind, "vacuum_truncate",
					   "VACUUM gives the free blocks at the end of the index file back to the operating system",
					   true, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "paths",
						 "jsonb paths shredded into columns, by index attribute name",
						 "", validate_paths, AccessExclusiveLock);
	add_string_reloption(col_relopt_kind, "compression",
						 "chunk compression: auto, none, lz4, zstd, encodings; per column: 'auto; col=zstd:9'",
						 "", sift_col_validate_compression, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "preagg",
						 "pre-aggregates of every unit: basic (Format 2 default), off, or cube(dim: measure, ...; dim2: ...)",
						 "", sift_col_validate_preagg, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "buckets",
						 "Format 2.0: the numeric leaves of map values and list elements whose values every element cube counts in five bins around two cuts, so that count(*) FILTER (WHERE value >= c1) and the like read the cubes: 'metrics.*: [6.0, 8.0]; items[].weight: [1, 5]' (default none)",
						 "", sift_col_validate_buckets, ShareUpdateExclusiveLock);
	add_bool_reloption(col_relopt_kind, "rollup_on_demand",
					   "Format 1 only (deprecated in 6.0; replaced by preagg in Format 2.0): A scan that reads units for lack of their rollups asks the background worker to rebuild them (default on)",
					   true, ShareUpdateExclusiveLock);
	add_bool_reloption(col_relopt_kind, "cluster_advice",
					   "Format 1 only (deprecated in 6.0; automatic in Format 2.0): sift.cluster_advice() may recommend a physical order or a key_cut for the table of this index, and CREATE INDEX may suggest key_cut (default on; maintenance only, not part of the format)",
					   true, ShareUpdateExclusiveLock);
	add_enum_reloption(col_relopt_kind, "array_lengths",
					   "Format 1 only (deprecated in 6.0; automatic in Format 2.0): The array columns of the index keep their cardinality and array_length(x, 1) as two integer columns of their own, so that cardinality(x), array_length(x, 1) and x IS [NOT] NULL are read without the arrays (about 1 byte a row for each array column): on for every array column, off for none, auto (default) is on for the index that CREATE INDEX or REINDEX builds and off for an index built before the option; a change is refused while the index holds segments",
					   array_lengths_names, SIFT_COL_ARRLEN_AUTO,
					   "Valid values are \"auto\", \"on\" and \"off\".", ShareUpdateExclusiveLock);
	add_enum_reloption(col_relopt_kind, "dict_lookup",
					   "Format 1 only (deprecated in 6.0; automatic in Format 2.0): A dictionary of 1,024 strings or more of the segments written from now on is stored in blocks that are read in place, without loading it whole, where that adds at most 3% to the segment (ids, hashes, uuids and long strings; short strings that repeat words stay in the compact form); the option adds the order of the strings, so that an equality, an IN list or a prefix test reads it in place too: auto (default) for the columns of point_tid_columns, key_columns and return_columns, on for every column, off for none (the segments are column format minor 14; the order is 4 bytes a string)",
					   dict_lookup_names, SIFT_COL_DICT_AUTO,
					   "Valid values are \"auto\", \"on\" and \"off\".", ShareUpdateExclusiveLock);
	add_bool_reloption(col_relopt_kind, "cube_minmax",
					   "Format 1 only (deprecated in 6.0; replaced by preagg in Format 2.0): The cube of every unit written from now on also holds the minimum and maximum of each integer measure per group; the segments are column format minor 7 (default on)",
					   true, ShareUpdateExclusiveLock);
	add_bool_reloption(col_relopt_kind, "key_table",
					   "Format 1 only (deprecated in 6.0; automatic in Format 2.0): The segments written from now on keep, for each key_columns leaf, a table of its distinct keys with the rows, sums, minima and maxima of each, where that adds at most 3% to the segment, so that count, sum, min and max WHERE key = x read one record of a segment, not its units; the segments are column format minor 22, which 3.4 and older libraries cannot read (default on)",
					   true, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "rollup_dims",
						 "Deprecated alias of rollup_columns, which wins when both are set",
						 "", sift_col_validate_rollup_dims, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "rollup_columns",
						 "Format 1 only (deprecated in 6.0; replaced by preagg in Format 2.0): the scalar columns that the rollup of the rows of every unit written from now on groups by: 'col, col' or 'col, col: measure, ...', 'auto' (default) or 'off'; the segments are column format minor 8",
						 "", sift_col_validate_rollup_columns, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "calendar_columns",
						 "Format 1 only (deprecated in 6.0; replaced by preagg in Format 2.0): the date, timestamp and timestamptz columns whose calendar cells (days, else months, else years) every unit written from now on keeps, so that a GROUP BY of date_trunc, extract or a cast of them, and a range, are answered from the cells; 'col, col', 'all' or 'off' (default all, unless the index has JSON paths; the cube holds at most 16 dimensions with the default dims, a list that does not fit is refused and 'all' keeps the columns that fit; the segments are column format minor 8)",
						 "", sift_col_validate_calendar_columns, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "key_columns",
						 "Format 1 only (deprecated in 6.0; replaced by skip_index in Format 2.0): the columns whose keys every unit written from now on keeps, as a key list or a bitmap where that takes a few percent of the unit (a count(DISTINCT column) over whole units reads no row, an equality or IN test skips the units that lack the key) and, for a column named here, as a bloom filter where it does not; 'col, col', 'off' or 'auto' (the int2, int4, int8 and date foreign key columns and the columns named *_id that are not unique, or unique when the index is key cut or the heap is not in their order, and that the cube does not hold; chosen by CREATE INDEX and REINDEX when the option is not set); the segments are column format minor 10, 15 for a key list or bitmap, 23 for a list of runs (default auto)",
						 NULL, sift_col_validate_key_columns, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "key_cut",
						 "Format 1 only (deprecated in 6.0; replaced by key_order in Format 2.0): the integer, date, timestamp, numeric and float columns, most significant first, whose range cuts the units that promotion, merge and REINDEX write (a key-cut unit lists its TIDs; the segments are column format minor 17); 'col, col', 'off' or 'auto' (CREATE INDEX and REINDEX sample the heap and cut by the first key-shaped column whose equality reads many units and that no ordered leaf competes with; a unit is a superblock otherwise; default auto)",
						 NULL, NULL, ShareUpdateExclusiveLock);
	add_int_reloption(col_relopt_kind, "key_cut_rows",
					  "Deprecated and ignored; accepted so that an index that stores it, a dump and ALTER INDEX .. RESET keep working",
					  0, 0, INT_MAX, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "order_columns",
						 "Deprecated and ignored; accepted so that an index that stores it, a dump and ALTER INDEX .. RESET keep working (the order arrays of order_array_columns answer what its sorted runs did)",
						 "", NULL, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "order_array_columns",
						 "Format 1 only (deprecated in 6.0; replaced by key_order in Format 2.0): the integer, date and timestamp columns whose segments written from now on also keep every row's key and heap address sorted, so that a range of the column of up to 16,384 rows and ORDER BY column LIMIT n above 32 read the entries between the bounds, whatever the number of units; 4 to 7 bytes a row for each column; the segments are column format minor 21; 'col, col', 'off' or 'auto' (CREATE INDEX and REINDEX choose up to two columns of 100,000 rows or more whose values are scattered over the heap, that is the default)",
						 NULL, sift_col_validate_order_array_columns, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "key_order",
						 "the integer, date, timestamp, numeric and float column, or 'group, key', whose order the rows are kept in: for one column it stands for key_cut and order_array_columns on it, for 'group, key' for order_array_columns on the key and order_array_group on the group (key_cut is left to the build), each while the option itself is not set; for a table that is stored in the order of the key (default none)",
						 "", sift_col_validate_key_order, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "order_layout",
						 "Format 1 only (deprecated in 6.0; replaced by key_order in Format 2.0): how the order arrays of order_array_columns are laid out: 'whole' keeps the key of every row, 'compact' keeps the heap address of every row and its key rounded to a bucket (the exact key is read from the table row where a scan needs it); 'auto' (default) keeps each chunk of 512 entries compact where that is at least a fifth smaller and whole elsewhere; a list gives a layout to columns: 'compact: ts, created; whole: id'. It never adds an array: order_array_columns says which columns have one",
						 "", sift_col_validate_order_layout, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "order_array_group",
						 "Format 1 only (deprecated in 6.0; replaced by key_order in Format 2.0): a column (integer, date or timestamp) that the arrays of order_array_columns are grouped by: they keep the rows sorted by this column and then the key, so that WHERE group = x ORDER BY column LIMIT n reads n entries of the group x whatever the number of units; a row with no value of it is not in them, and ORDER BY column LIMIT n without the condition reads the units; 3 to 7 bytes a row for each column (default none)",
						 "", sift_col_validate_order_array_group, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "hll_columns",
						 "Format 1 only (deprecated in 6.0; replaced by sketches in Format 2.0): the int2, int4, int8, date, timestamp, timestamptz, text, varchar and uuid columns whose distinct values every unit written from now on keeps as a HyperLogLog sketch (sift.approx_count_distinct reads one sketch a unit, not the rows; count(DISTINCT) stays exact); the segments are column format minor 18 (default none)",
						 "", sift_col_validate_hll_columns, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "sketches",
						 "the sketches every part of a format major 2 index written from now on keeps of its columns: 'kll(latency, size(k=400)); hll(user_id)' (default none). kll keeps a quantile sketch of an int2, int4, int8, float4, float8, numeric, date, timestamp or timestamptz column (k from 64 to 1024, default 200; sift.approx_percentile and sift.approx_quantiles read one sketch a part, not the rows, when 1% or less of the rows are dead, pending or in no sketch); hll is the list of hll_columns",
						 "", sift_col_validate_sketches, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "skip_index",
						 "the columns of a format major 2 index that get a skipping index for high cardinality, written with every part from now on: 'column: bloom' (a Bloom filter of the values of each granule, for equality and IN) or 'column: trigram' (a filter of the three byte windows of a string, for LIKE and ILIKE), separated by commas (default none). The exact summaries of the columns with few distinct values are always written",
						 "", sift_col_validate_skip_index, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "time_slice",
						 "time interval for N-epoch partitioning of Format Major 2 parts ('off', or '[N] day|week|month|quarter|year'; default none)",
						 "", sift_col_validate_time_slice, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "point_columns",
						 "Deprecated and ignored; accepted so that an index that stores it, a dump and ALTER INDEX .. RESET keep working (point_tid_columns lists the heap addresses of the rows of a column)",
						 "", NULL, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "count_columns",
						 "Format 1 only (deprecated in 6.0; automatic in Format 2.0): the text columns whose dictionary of 1,024 strings or more every segment written from now on stores with the rows of each string in byte order (the columns whose dictionary is read in place do so unless this is off, the ones named here also get that order), so that count(*) of a prefix (LIKE 'abc%'), a range or an equality of the column over segments with no dead row reads two positions of the dictionary and no row; 0.1 to 1 byte for each distinct string, the segments are column format minor 24, which only 3.5 and later read (default empty: automatic; off: none)",
						 "", sift_col_validate_count_columns, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "point_tid_columns",
						 "Format 1 only (deprecated in 6.0; automatic in Format 2.0): the plain integer, text and uuid columns whose point directory lists the heap addresses of the rows, not their numbers in the segment (an equality or a short IN list of the access method then returns the rows' addresses from the directory without reading a unit, and the heap checks them; a unit with a dead row is read instead); the segments are column format minor 33 or more (37 from 3.7), which only 3.7 and later read, and the lists take 1 to 5 bytes per row (default none)",
						 "", sift_col_validate_point_tid_columns, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "track_changes",
						 "the column that identifies a row (off, auto = the primary key when the index holds it, else off with a NOTICE, or a column with a unique index of its own, NOT NULL): the index records the entries of the row versions that stopped being live (an UPDATE, a key change, a DELETE) in a tombstone log, so that a read of rows changed and not yet vacuumed can leave the heap out. It installs two internal statement triggers on the table (AFTER UPDATE and AFTER DELETE), dropped with the index, and writes a baseline of the dead versions in a pass over the heap (column format minor 43, which only 4.0 and later read); it adds the column to point_tid_columns",
						 "auto", sift_col_validate_track_changes, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "connect",
						 "connects this index to the sift_col index of the table it joins: 'fk -> [schema.]parent(key)' names the column of this index that holds the parent key, the parent table (in the schema of this index's table when not qualified) and its key column; the parent columns that queries read come from the parent's own index. The parent index (the one that tracks the key) keeps a journal of the keys its updates and deletes end, and this index depends on it, so DROP INDEX of the parent index needs CASCADE (column format minor 44, which only 4.3 and later read); the key is an int2, int4 or int8 column (default none)",
						 "", sift_col_validate_connect, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "list_lookup",
							 "Format 2.0: derive list keys through journaled relations",
							 NULL, sift_list_lookup_validate, AccessExclusiveLock);
	add_string_reloption(col_relopt_kind, "scope",
						 "Declares that the rows of this index are also cut by a key they reach through a table of (member, scope) pairs: 'key_name: fk -> [schema.]relation(member, scope_key) [cols(..)] [max_multiplicity(n)]' names the derived key, the column of this index that holds the member key, the relation (in the schema of this index's table when not qualified) and its two integer columns, which a btree covers (unique, or not: a pair may then be several rows); several scopes are separated by ';' (4 at most). The index depends on that btree, so DROP INDEX of it needs CASCADE; 'off' or RESET removes the declaration (column format minor 45, which only 5.0 and later read; default none)",
						 "", sift_col_validate_scope, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "projection",
						 "Comma-separated recipe names written by sift.projection_index as registry metadata. sift.projection_status checks coverage against the current definitions (default none)",
						 "", sift_col_validate_projection, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "return_columns",
						 "Format 1 only (deprecated in 6.0; automatic in Format 2.0): the text, varchar and uuid columns an index-only scan returns from the index (their strings are read from the dictionary of the segment; default none: a query that needs one reads the heap)",
						 "", sift_col_validate_return_columns, ShareUpdateExclusiveLock);
	add_int_reloption(col_relopt_kind, "superunit",
					  "Format 1 only (deprecated in 6.0; replaced by preagg in Format 2.0): Units per superunit summary: the sums and the cube of every group of this many consecutive units of a segment are stored once more, merged, and answer a query that no predicate cuts through from one read; the segments written from now on are column format minor 12 (0: none, else 2 to 256; default 16)",
					  SIFT_SUPER_DEFAULT_FAN, 0, SIFT_SUPER_MAX_FAN, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "rollup",
						 "Deprecated alias of rollup_leaves, which wins when both are set",
						 "", sift_col_validate_rollup, ShareUpdateExclusiveLock);
	add_string_reloption(col_relopt_kind, "rollup_leaves",
						 "Format 1 only (deprecated in 6.0; replaced by preagg in Format 2.0): the leaves of array elements and map values that the rollup of every unit groups by: 'leaf, leaf, ...', 'auto' (default) or off",
						 "", sift_col_validate_rollup_leaves, ShareUpdateExclusiveLock);
}

static const relopt_parse_elt col_relopt_tab[] = {
	SIFT_MAINT_RELOPTS,
	{"compact_l0_threshold", RELOPT_TYPE_INT, offsetof(SiftColOptions, compact_l0_threshold)},
	{"dead_scale_factor", RELOPT_TYPE_REAL, offsetof(SiftColOptions, dead_scale_factor)},
	{"write_buffer_limit", RELOPT_TYPE_INT, offsetof(SiftColOptions, write_buffer_limit)},
	{"dead_rewrite_pct", RELOPT_TYPE_INT, offsetof(SiftColOptions, dead_rewrite_pct)},
	{"vacuum_truncate", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, vacuum_truncate)},
	{"paths", RELOPT_TYPE_STRING, offsetof(SiftColOptions, paths)},
	{"compression", RELOPT_TYPE_STRING, offsetof(SiftColOptions, compression)},
	{"preagg", RELOPT_TYPE_STRING, offsetof(SiftColOptions, preagg)},
	{"buckets", RELOPT_TYPE_STRING, offsetof(SiftColOptions, buckets)},
	{"rollup", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup)},
	{"rollup_dims", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup_dims)},
	{"rollup_leaves", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup_leaves)},
	{"rollup_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup_columns)},
	{"calendar_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, calendar_columns)},
	{"rollup_on_demand", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, rollup_on_demand)},
	{"cluster_advice", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, cluster_advice)},
	{"cube_minmax", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, cube_minmax)},
	{"key_table", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, key_table)},
	{"array_lengths", RELOPT_TYPE_ENUM, offsetof(SiftColOptions, array_lengths)},
		{"dict_lookup", RELOPT_TYPE_ENUM, offsetof(SiftColOptions, dict_lookup)},
	{"return_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, return_columns)},
	{"superunit", RELOPT_TYPE_INT, offsetof(SiftColOptions, superunit)},
	{"order_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_columns)},
	{"order_array_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_array_columns)},
	{"key_order", RELOPT_TYPE_STRING, offsetof(SiftColOptions, key_order)},
	{"order_layout", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_layout)},
	{"order_array_group", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_array_group)},
	{"hll_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, hll_columns)},
	{"sketches", RELOPT_TYPE_STRING, offsetof(SiftColOptions, sketches)},
	{"skip_index", RELOPT_TYPE_STRING, offsetof(SiftColOptions, skip_index)},
	{"time_slice", RELOPT_TYPE_STRING, offsetof(SiftColOptions, time_slice)},
	{"key_cut", RELOPT_TYPE_STRING, offsetof(SiftColOptions, key_cut)},
	{"key_cut_rows", RELOPT_TYPE_INT, offsetof(SiftColOptions, key_cut_rows)},
	{"key_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, key_columns)},
	{"point_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, point_columns)},
	{"count_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, count_columns)},
	{"point_tid_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, point_tid_columns)},
	{"track_changes", RELOPT_TYPE_STRING, offsetof(SiftColOptions, track_changes)},
	{"connect", RELOPT_TYPE_STRING, offsetof(SiftColOptions, connect)},
	{"scope", RELOPT_TYPE_STRING, offsetof(SiftColOptions, scope)},
	{"list_lookup", RELOPT_TYPE_STRING, offsetof(SiftColOptions, list_lookup)},
	{"projection", RELOPT_TYPE_STRING, offsetof(SiftColOptions, projection)},
};

/*
 * The columns key_order stands for are appended to the options, where the accessors of the options it fills read them while those are not set. 'a, b' is a
 * group and a key (the group of the order arrays; key_cut is left to the build, which cuts by the group where the units read by an equality on it are many), 'a' is
 * a key (key_cut and order_array_columns; the point directory is left out, it makes the index 71 to 95% larger for lists of the key alone). The columns are trimmed: 'a,b' and 'a , b' are the same option.
 * A column may be followed by ASC or DESC and NULLS FIRST or NULLS LAST (format major 2): ko_flags holds how each is ordered, the NULLs of a DESC column first unless it says otherwise.
 */
static void
key_order_expand(SiftColOptions **op)
{
	SiftColOptions *o = *op;
	const char *spec = (const char *) o + o->key_order;
	bool		autochosen = strncmp(spec, "auto:", 5) == 0;
	SiftKeyOrderItem items[SIFT_KEY_ORDER_MAX];
	int			n;
	size_t		base = VARSIZE(o),
				need = 0;
	char	   *dst;

	if (strcmp(spec, "off") == 0 || strcmp(spec, "auto") == 0)
		return;
	if (sift_key_order_parse(autochosen ? spec + 5 : spec, items, &n, false) != NULL)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid value for key_order: \"%s\"", spec)));
	for (int i = 0; i < n; i++)
		need += strlen(items[i].name) + 1;
	o = repalloc(o, base + need + 1);
	dst = (char *) o + base;
	o->ko_n = n;
	for (int i = 0; i < n; i++)
	{
		o->ko_name[i] = dst - (char *) o;
		o->ko_flags[i] = items[i].flags;
		dst += sprintf(dst, "%s", items[i].name) + 1;
	}
	o->ko_lead = o->ko_name[0];
	o->ko_last = o->ko_name[n - 1];
	o->ko_group = n == 2 ? o->ko_lead : 0;
	o->ko_key = n == 2 || autochosen ? 0 : o->ko_lead;
	o->ko_auto = autochosen;
	SET_VARSIZE(o, dst - (char *) o);
	*op = o;
	for (int i = 0; i < n; i++)
		pfree(items[i].name);
}

/* The older name counts when the new one is empty (the strings live in the same bytea, so the offset is shared) */
static void
alias_string(const SiftColOptions *o, int old, int *neu)
{
	if (old && *((const char *) o + old) && !(*neu && *((const char *) o + *neu)))
		*neu = old;
}

/* the column track_changes names, without the quotes it was written in ("Order Id"): taken out once where the options are built, so that every reader has the name as it is */
static void
row_key_unquote(SiftColOptions *o)
{
	char	   *text = (char *) o + o->track_changes;
	const char *p = text;
	char	   *name = sift_ident_take(&p, "");

	strcpy(text, name);
	pfree(name);
}

/* The 5.x options that only Format 1 reads: a Format 2.0 index accepts and ignores them (the description of each says what replaces it) */
static const char *const format1_only_relopts[] = {
	"key_cut", "order_array_columns", "order_array_group", "order_layout", "calendar_columns", "cube_minmax", "rollup_columns", "rollup_leaves",
	"rollup_on_demand", "superunit", "hll_columns", "key_columns", "key_table", "count_columns", "dict_lookup", "array_lengths", "point_tid_columns",
	"return_columns", "cluster_advice", "write_buffer_limit",
};

/* whether the statement wrote this option: it is not among the options the index had before, or has another value there */
static bool
relopt_written(const DefElem *def, List *before)
{
	foreach_ptr(DefElem, old, before)
		if (strcmp(old->defname, def->defname) == 0)
			return strcmp(defGetString(old), defGetString((DefElem *) def)) != 0;
	return true;
}

/* Said where a Format 2.0 index is built or altered, for each Format 1 option the statement wrote (before: the options the index had, 0 for a build) */
void
sift_col_warn_f2_deprecated_relopts(Relation index, Datum before)
{
	HeapTuple	tuple = SearchSysCache1(RELOID, ObjectIdGetDatum(RelationGetRelid(index)));
	bool		isnull;
	Datum		stored;
	List	   *had = untransformRelOptions(before);

	SIFT_INVARIANT(HeapTupleIsValid(tuple), "sift_col: the pg_class row of index %u exists", RelationGetRelid(index));
	stored = SysCacheGetAttr(RELOID, tuple, Anum_pg_class_reloptions, &isnull);
	if (!isnull)
		foreach_ptr(DefElem, def, untransformRelOptions(stored))
			if (sift_find_name(format1_only_relopts, lengthof(format1_only_relopts), def->defname) >= 0 && relopt_written(def, had))
				sift_relopt_removed_notice(def->defname);
	ReleaseSysCache(tuple);
}

/* A CREATE INDEX wrote the Format 1 options it says; a REINDEX, in place or as the copy of REINDEX CONCURRENTLY, rebuilds the index with the options it already stored */
void
sift_col_warn_f2_build_relopts(Relation heap, Relation index)
{
	if (!ReindexIsProcessingIndex(RelationGetRelid(index)) && !OidIsValid(sift_col_swap_origin(heap, index, false)))
		sift_col_warn_f2_deprecated_relopts(index, (Datum) 0);
}

bytea *
am_col_amoptions(Datum reloptions, bool validate)
{
	SiftColOptions *o = build_reloptions(reloptions, validate, col_relopt_kind, sizeof(SiftColOptions), col_relopt_tab, lengthof(col_relopt_tab));

	if (validate && o && o->compact_l0_threshold != -1 && o->compact_l0_threshold < 2)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("compact_l0_threshold must be -1 or at least 2")));
	if (validate && o && o->dead_scale_factor < 0 && o->dead_scale_factor != -1)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("dead_scale_factor must be -1 or between 0 and 1")));
	SIFT_TEST_GATE(validate && sift_test_alter_gate, 14);
	if (o)
	{
		alias_string(o, o->rollup, &o->rollup_leaves);
		alias_string(o, o->rollup_dims, &o->rollup_columns);
	}
	if (validate && o && reloptions != (Datum) 0)
		foreach_ptr(DefElem, def, untransformRelOptions(reloptions))
		{
			if (strcmp(def->defname, "rollup") == 0)
				sift_relopt_alias_notice("rollup", "rollup_leaves");
			else if (strcmp(def->defname, "rollup_dims") == 0)
				sift_relopt_alias_notice("rollup_dims", "rollup_columns");
			else if (strcmp(def->defname, "key_cut_rows") == 0 || strcmp(def->defname, "point_columns") == 0 || strcmp(def->defname, "order_columns") == 0)
				sift_relopt_removed_notice(def->defname);
		}

	if (validate && o && (o->superunit == 1 || o->superunit > sift_limit(super_fan_max, SIFT_SUPER_MAX_FAN)))
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("superunit must be 0 or between %d and %d", SIFT_SUPER_MIN_FAN, (int) sift_limit(super_fan_max, SIFT_SUPER_MAX_FAN))));
	if (o && o->key_order && *((const char *) o + o->key_order))
		key_order_expand(&o);
	if (o && o->track_changes && *((const char *) o + o->track_changes) == '"')
		row_key_unquote(o);
	return (bytea *) o;
}
#ifdef SIFT_TESTING
/* The options of an index with none set and the table that parses them, for sift._test_reloptions() */
extern const void *sift_col_test_reloptions(const relopt_parse_elt **tab, int *n);

const void *
sift_col_test_reloptions(const relopt_parse_elt **tab, int *n)
{
	*tab = col_relopt_tab;
	*n = lengthof(col_relopt_tab);
	return am_col_amoptions((Datum) 0, false);
}
#endif

