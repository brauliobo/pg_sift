#include "postgres.h"

#include "agg/topn/tourn.h"
#include "bm25/runs.h"
#include "col/f2/cube/int.h"
#include "col/f2/scope/int.h"
#include "core/bounds.h"
#include "core/limits.h"
#include "core/bounds_eval.h"

#ifdef SIFT_TESTING

#include "funcapi.h"
#include "utils/builtins.h"
#include "core/steps.h"
#include "core/test_guc.h"
#include "agg/vexpr/vexpr.h"
#include "agg/vk/vk.h"
#include "agg/win/datebin.h"
#include "agg/filter/pivot.h"
#include "agg/first/first.h"
#include "agg/par/rows.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/lateral_union.h"
#include "agg/scope/scope.h"
#include "bm25/dict/dict.h"
#include "bm25/eval/eval.h"
#include "bm25/query/query.h"
#include "col/col.h"
#include "col/compress.h"
#include "col/f2/compact/adopt.h"
#include "col/f2/compact/compact.h"
#include "col/f2/cube/meta.h"
#include "col/f2/defaults.h"
#include "col/f2/del/delvec.h"
#include "col/f2/kll/kll.h"
#include "col/f2/point_dir.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/prefetch/prefetch.h"
#include "col/f2/proj/proj.h"
#include "col/f2/build/stage.h"
#include "col/f2/tier/tier.h"
#include "col/granule/int.h"
#include "col/kll.h"
#include "col/skip/skip.h"
#include "col/f1/gorder/gorder.h"
#include "col/f1/preagg/preagg.h"
#include "col/f1/src_meta.h"
#include "col/scope/scope.h"
#include "col/f1/setsum.h"
#include "col/shred/shred.h"
#include "col/keystore/keystore.h"
#include "core/range.h"
#include "core/wide_datum.h"
#include "core/f2/fsm/fsm.h"
#include "core/maint/sched.h"
#include "core/sift.h"
#include "table/f1/table.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/gcache.h"
#include "table/f2/lock/esc.h"

uint64_t	sift_steps[SIFT_STEP_COUNT];

const int64_t sift_limit_default[SIFT_LIM_COUNT] = {
#define X(id, macro, file, value, unit, what, behaviour, setting, hooked) [SIFT_LIM_##id] = (value),
	SIFT_LIMITS(X)
#undef X
};

typedef struct SiftLimitRow
{
	const char *id;
	const char *macro;
	bool		hooked;
} SiftLimitRow;

static const SiftLimitRow limit_rows[SIFT_LIM_COUNT] = {
#define X(id, macro, file, value, unit, what, behaviour, setting, hooked) [SIFT_LIM_##id] = {#id, macro, (hooked) != 0},
	SIFT_LIMITS(X)
#undef X
};

int64_t		sift_limit_eff[SIFT_LIM_COUNT];
static char *test_limits;

/* 'id=value,...' into a per-limit array, -1 for a limit that is not named; a value is between 0 and the default (the setting only lowers) */
static bool
limits_check(char **newval, void **extra, GucSource source)
{
	int64	   *ov;
	char	   *copy = pstrdup(*newval);
	char	   *save = NULL;

	ov = guc_malloc(LOG, sizeof(int64) * SIFT_LIM_COUNT);
	if (ov == NULL)
		return false;
	memset(ov, 0xff, sizeof(int64) * SIFT_LIM_COUNT);
	for (char *item = strtok_r(copy, ",", &save); item != NULL; item = strtok_r(NULL, ",", &save))
	{
		char	   *eq;
		char	   *end;
		int64		v;
		int			i;

		while (*item == ' ')
			item++;
		eq = strchr(item, '=');
		if (eq == NULL || eq == item)
		{
			GUC_check_errmsg("invalid item \"%s\" in sift.test_limits", item);
			GUC_check_errhint("Use id=value, separated by commas.");
			goto bad;
		}
		*eq = '\0';
		for (end = eq - 1; end > item && *end == ' '; end--)
			*end = '\0';
		for (i = 0; i < SIFT_LIM_COUNT; i++)
			if (strcmp(limit_rows[i].id, item) == 0)
				break;
		if (i == SIFT_LIM_COUNT)
		{
			GUC_check_errmsg("unknown limit \"%s\" in sift.test_limits", item);
			GUC_check_errhint("The ids are the first column of SIFT_LIMITS in src/core/limits.h.");
			goto bad;
		}
		if (!limit_rows[i].hooked)
		{
			GUC_check_errmsg("limit \"%s\" cannot be lowered by sift.test_limits: no code reads it through sift_limit() yet", item);
			GUC_check_errhint("Wire the site and set hooked to 1 in its row of src/core/limits.h.");
			goto bad;
		}
		errno = 0;
		v = strtoll(eq + 1, &end, 10);
		while (*end == ' ')
			end++;
		if (errno != 0 || end == eq + 1 || *end != '\0' || v < 0 || v > sift_limit_default[i])
		{
			GUC_check_errmsg("invalid value \"%s\" for limit \"%s\"", eq + 1, item);
			GUC_check_errhint("A value is a number from 0 to the default, " INT64_FORMAT ".", sift_limit_default[i]);
			goto bad;
		}
		if (v == 0 && (i == SIFT_LIM_f2_granule_rows || i == SIFT_LIM_owner_run ||
					   i == SIFT_LIM_fsm_release_batch || i == SIFT_LIM_fsm_root_slabs || i == SIFT_LIM_fsm_chain_slabs ||
					   i == SIFT_LIM_fsm_sparse_scan ||
					   i == SIFT_LIM_tbl_wbuf_min_kb || i == SIFT_LIM_max_wide_alloc_bytes ||
					   i == SIFT_LIM_s3_part_min || i == SIFT_LIM_rowbuf_rows ||
					   i == SIFT_LIM_rowbuf_elems || i == SIFT_LIM_bm25_facet_chunk_sbs ||
					   i == SIFT_LIM_probe_batch_bytes || i == SIFT_LIM_doc_terms ||
					   i == SIFT_LIM_defaults_total_bytes || i == SIFT_LIM_merge_fanin ||
					   i == SIFT_LIM_unit_rows || i == SIFT_LIM_compact_fanout ||
					   i == SIFT_LIM_compact_l0_fanout || i == SIFT_LIM_compact_l0_max ||
					   i == SIFT_LIM_compact_l1_max || i == SIFT_LIM_stage_fanin_cap ||
					   i == SIFT_LIM_write_buffer_kb || i == SIFT_LIM_table_vblocks ||
					   i == SIFT_LIM_star_join_parts || i == SIFT_LIM_super_fan_max ||
					   i == SIFT_LIM_par_build_workers || i == SIFT_LIM_maint_workers ||
					   i == SIFT_LIM_shared_tables || i == SIFT_LIM_arena_slots ||
					   i == SIFT_LIM_rollup_workers || i == SIFT_LIM_float_sum_rows ||
					   i == SIFT_LIM_tbl_f2_columns || i == SIFT_LIM_kll_k_max ||
					   i == SIFT_LIM_scope_spill_blk || i == SIFT_LIM_shred_groups || i == SIFT_LIM_drop_events))
		{
			GUC_check_errmsg("limit \"%s\" must be positive", item);
			goto bad;
		}
		ov[i] = v;
	}
	pfree(copy);
	*extra = ov;
	return true;

bad:
	pfree(copy);
	guc_free(ov);
	return false;
}

static void
limits_assign(const char *newval, void *extra)
{
	const int64 *ov = extra;

	for (int i = 0; i < SIFT_LIM_COUNT; i++)
		sift_limit_eff[i] = ov[i] >= 0 ? ov[i] : sift_limit_default[i];
}

static const SiftTestStringGuc limits_gucs[] = {
	{"sift.test_limits", "Testing: lowers fixed limits, 'id=value,...' (ids: src/core/limits.h; sift._test_limits() lists them).", &test_limits, "", limits_check, limits_assign},
};

void
sift_limits_init(void)
{
	memcpy(sift_limit_eff, sift_limit_default, sizeof(sift_limit_eff));
	SIFT_TEST_REG_STRINGS(limits_gucs);
}

PG_FUNCTION_INFO_V1(sift_test_limits);

/* id, macro, default, effective, hooked of every limit of the registry */
Datum
sift_test_limits(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;

	InitMaterializedSRF(fcinfo, 0);
	for (int i = 0; i < SIFT_LIM_COUNT; i++)
	{
		Datum		vals[5];
		bool		nulls[5] = {false};

		vals[0] = CStringGetTextDatum(limit_rows[i].id);
		vals[1] = CStringGetTextDatum(limit_rows[i].macro);
		vals[2] = Int64GetDatum(sift_limit_default[i]);
		vals[3] = Int64GetDatum(sift_limit_eff[i]);
		vals[4] = BoolGetDatum(limit_rows[i].hooked);
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, vals, nulls);
	}
	return (Datum) 0;
}

#endif
