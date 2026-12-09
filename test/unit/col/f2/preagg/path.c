#include "col/f2/preagg/path.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static const SiftColDef leaves[] = {
	{.parent = -1,.kind = SIFT_COLK_SCALAR,.path = "",.name = "vendor_id",.type = SIFT_COLT_INT8,.store = SIFT_COLS_INT},
	{.parent = -1,.kind = SIFT_COLK_GROUP,.path = "events.items[]"},
	{.parent = 1,.kind = SIFT_COLK_SCALAR,.path = "events.items[].kind",.type = SIFT_COLT_TEXT,.store = SIFT_COLS_STR},
	{.parent = 1,.kind = SIFT_COLK_SCALAR,.path = "events.items[].score",.type = SIFT_COLT_FLOAT8,.store = SIFT_COLS_F8},
	{.parent = 1,.kind = SIFT_COLK_SCALAR,.path = "events.items[].quantity",.type = SIFT_COLT_INT4,.store = SIFT_COLS_INT},
	{.parent = -1,.kind = SIFT_COLK_GROUP,.path = "metrics.*"},
	{.parent = 5,.kind = SIFT_COLK_SCALAR,.path = "metrics.*#key",.type = SIFT_COLT_TEXT,.store = SIFT_COLS_STR},
	{.parent = 5,.kind = SIFT_COLK_SCALAR,.path = "metrics.*",.type = SIFT_COLT_FLOAT8,.store = SIFT_COLS_F8},
	{.parent = -1,.kind = SIFT_COLK_GROUP,.path = "more.items[]"},
	{.parent = 8,.kind = SIFT_COLK_SCALAR,.path = "more.items[].status",.type = SIFT_COLT_TEXT,.store = SIFT_COLS_STR},
	{.parent = -1,.kind = SIFT_COLK_SCALAR,.name = "amount",.type = SIFT_COLT_NUMERIC,.store = SIFT_COLS_INT},
	{.parent = -1,.kind = SIFT_COLK_SCALAR,.name = "uuid",.type = SIFT_COLT_UUID,.store = SIFT_COLS_STR},
	{.parent = -1,.kind = SIFT_COLK_SCALAR,.name = "payload",.type = SIFT_COLT_BYTEA,.store = SIFT_COLS_STR},
	{.parent = -1,.kind = SIFT_COLK_SCALAR,.name = "lossy",.type = SIFT_COLT_TEXT,.store = SIFT_COLS_STR,.flags = SIFT_COLD_LOSSY},
	{.parent = -1,.kind = SIFT_COLK_SCALAR,.name = "wide_amount",.type = SIFT_COLT_NUMERIC,.store = SIFT_COLS_INT,.lanes = 2}
};

int
main(void)
{
	const SiftColSchema base = {.ncols = lengthof(leaves),.cols = (SiftColDef *) leaves};
	const char *dims[] = {"kind", "events.items[].quantity"};
	const char *row_dims[] = {"amount", "uuid", "payload"};
	const char *map_dims[] = {"key"};
	const SiftPreaggPathMeasure measures[] = {{NULL, SPM_COUNT_STAR}, {"score", SPM_AVG}, {"kind", SPM_COUNT_DISTINCT}};
	const SiftPreaggPathMeasure map_measures[] = {{"value", SPM_SUM}};
	const SiftListLookupDecl lookup = {.list_path = "events.items[]",.fk = "vendor_id",.raw = {"kind"},.out = {"label"}};
	const SiftPreaggPathSpec valid = {
		.unnest = "events.items",.ndims = lengthof(dims),.dims = dims,.nmeasures = lengthof(measures),.measures = measures,
		.bucket = "score",.cuts = {6, 8},.per_fact = true,.list_lookup = &lookup
	};
	SiftPreaggPathSpec map = {
		.unnest = "metrics.*",.ndims = 1,.dims = map_dims,.nmeasures = 1,.measures = map_measures,.bucket = "value",.cuts = {6, 8}
	};
	const SiftPreaggPathSpec invalid[] = {
		{.ndims = 1,.dims = (const char *const []) {"wide_amount"}},
		{.ndims = 1,.dims = (const char *const []) {"lossy"}},
		{.nmeasures = -1},
		{.nmeasures = SIFT_PREAGG_MAX_MEAS + 1,.measures = (SiftPreaggPathMeasure[SIFT_PREAGG_MAX_MEAS + 1]) {{0}}},
		{.unnest = "events[].items"},
		{.unnest = "events.items[].kind"},
		{.unnest = "events.items",.ndims = 1,.dims = (const char *const []) {"more.items[].status"}},
		{.unnest = "events.items",.ndims = 2,.dims = (const char *const []) {"kind", "events.items[].kind"}},
		{.unnest = "events.items",.nmeasures = 1,.measures = (SiftPreaggPathMeasure[]) {{"kind", SPM_SUM}}},
		{.unnest = "events.items",.nmeasures = 1,.measures = (SiftPreaggPathMeasure[]) {{"metrics.*", SPM_COUNT}}},
		{.unnest = "events.items",.bucket = "quantity",.cuts = {6.5, 8}},
		{.unnest = "events.items",.bucket = "score",.cuts = {8, 6}},
		{.unnest = "events.items",.bucket = "score",.cuts = {6, INFINITY}},
		{.unnest = "events.items",.bucket = "kind",.cuts = {6, 8}},
		{.per_fact = true},
		{.unnest = "more.items",.list_lookup = &lookup},
		{.unnest = "events.items",.list_lookup = &(SiftListLookupDecl) {.fk = "kind",.raw = {"kind"}}},
		{.unnest = "events.items",.list_lookup = &(SiftListLookupDecl) {.fk = "vendor_id",.raw = {"score"}}},
		{.unnest = "events.items",.list_lookup = &(SiftListLookupDecl) {.fk = "vendor_id",.raw = {"more.items[].status"}}}
	};
	SiftPreaggPaths paths;
	SiftPreaggSketchSpec sketch;

	pgshim_keep();
	SIFT_CHECK(sift_preagg_paths_validate(&base, &valid, &paths) == NULL);
	SIFT_CHECK(paths.group == 1 && paths.dim[0] == 2 && paths.dim[1] == 4);
	SIFT_CHECK(paths.measure[0] == -1 && paths.measure[1] == 3 && paths.measure[2] == 2 && paths.bucket == 3);
	SIFT_CHECK(paths.fk == 0 && paths.raw[0] == 2 && paths.raw[1] == -1 && paths.bypass == -1);
	SIFT_CHECK(sift_preagg_sketch_path(&base, paths.group, "kind", false, 200, &sketch) == NULL && sketch.kind == SIFT_PSK_HLL_BYTES);
	SIFT_CHECK(sift_preagg_sketch_path(&base, paths.group, "score", true, 200, &sketch) == NULL && sketch.leaf == 3);
	SIFT_CHECK(sift_preagg_sketch_path(&base, paths.group, "score", true, 0, &sketch) != NULL);
	SIFT_CHECK(sift_preagg_sketch_path(&base, paths.group, "score", false, 0, &sketch) != NULL);
	SIFT_CHECK(sift_preagg_sketch_path(&base, -1, "uuid", false, 0, &sketch) == NULL && sketch.kind == SIFT_PSK_HLL_BYTES);
	SIFT_CHECK(sift_preagg_paths_validate(&base, &(SiftPreaggPathSpec) {.ndims = lengthof(row_dims),.dims = row_dims}, &paths) == NULL);
	for (int i = 0; i < lengthof(row_dims); i++)
		SIFT_CHECK(paths.dim[i] == 10 + i);
	SIFT_CHECK(sift_preagg_paths_validate(&base, &map, &paths) == NULL);
	SIFT_CHECK(paths.group == 5 && paths.dim[0] == 6 && paths.measure[0] == 7 && paths.bucket == 7);
	for (size_t i = 0; i < lengthof(invalid); i++)
		SIFT_CHECKF(sift_preagg_paths_validate(&base, &invalid[i], &paths) != NULL, "case %zu must fail", i);
	pgshim_reset();
	return sift_check_summary();
}
