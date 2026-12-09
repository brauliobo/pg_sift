#include "postgres.h"

#ifdef SIFT_TESTING
#include <time.h>

#include "fmgr.h"
#include "tcop/tcopprot.h"
#include "utils/builtins.h"

#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"

PG_FUNCTION_INFO_V1(sift_test_cte_cpu_ms);
Datum
sift_test_cte_cpu_ms(PG_FUNCTION_ARGS)
{
	PG_RETURN_FLOAT8(clock() * (1000.0 / CLOCKS_PER_SEC));
}

PG_FUNCTION_INFO_V1(sift_test_cte_full_join_order);
Datum
sift_test_cte_full_join_order(PG_FUNCTION_ARGS)
{
	const char *sql = text_to_cstring(PG_GETARG_TEXT_PP(0));
	RawStmt    *raw = linitial_node(RawStmt, pg_parse_query(sql));
	Query	   *query = linitial_node(Query, pg_analyze_and_rewrite_fixedparams(raw, sql, NULL, 0, NULL));
	CommonTableExpr *base = linitial_node(CommonTableExpr, query->cteList);
	bool		needs_order = false;

	PG_RETURN_BOOL(sift_cte_readers_raise_alike(query, query, base, sift_cte_folded_cache(), SIFT_CTE_READERS_TAKE_OR_EVALUATE, 0, NULL,
											  NIL, false, NULL, &needs_order, NULL, NULL, NULL) && needs_order);
}
#endif
