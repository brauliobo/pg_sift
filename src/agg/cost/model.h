/*
 * agg/cost/model.h - the cost of a SiftAgg path from five inputs and the cost parameters of PostgreSQL itself (seq_page_cost,
 * cpu_operator_cost, cpu_tuple_cost, parallel_setup_cost, parallel_tuple_cost): no constant fitted to a machine, so the price follows
 * the settings of the user.
 */
#ifndef SIFT_AGG_COST_MODEL_H
#define SIFT_AGG_COST_MODEL_H

#include "core/host.h"
#include "core/granule_rows.h"

#include "nodes/nodes.h"

#define SIFT_DIRECT_MAX			65536
/* the bytes of a table of groups the private cache of a core holds, and the last level cache: past the first a lookup starts missing, past the second each one costs SIFT_LLC_MISS_FACTOR */
#define SIFT_L2_EST_BYTES		(512.0 * 1024.0)
#define SIFT_LLC_EST_BYTES		(16.0 * 1024.0 * 1024.0)
#define SIFT_LLC_MISS_FACTOR	2.5
/* the part of a worker that is not lost to the barrier of the two-phase merge and the traffic of the shared partitions */
#define SIFT_PAR_EFFICIENCY		0.85
/* a parallel plan must be this much cheaper than the serial one: the launch of the workers and the merge of their groups cost tens of milliseconds the plan prices only in part */
#define SIFT_PAR_MIN_GAIN		0.15
/* the operators the scan spends before its first row: the source opened and its first unit decoded (0.1 ms measured warm), and for each partition it reads, the open of its own index (40 us) */
#define SIFT_OPEN_OPS			40000.0
/* A stored map expansion opens the element lanes directly, without preparing parent tuples for the function scan. */
#define SIFT_OPEN_MAP_OPS		20000.0
/* 0.6M warm instructions out of 4.6M on the dirty-pages scan, including its first part. */
#define SIFT_CACHED_OPEN_OPS	7000.0
#define SIFT_OPEN_PART_OPS		7000.0
/* opening an F2 part file inside an already-open relation reads cached metadata, not a PG relation/relcache entry */
#define SIFT_OPEN_F2_PART_OPS	1000.0
/* the operators of a page of a scope summary its read finds in the buffers: the pin and the search of the page and the decode of the cube it holds (0.5 us warm) */
#define SIFT_SCOPE_PAGE_OPS		200.0
/* the operators of the fetch of one row of a sift_table by its tag: its locate in the row index, the pin of its part and the decode of its cells (1.3 us warm, six rows of its sequential scan) */
#define SIFT_TABLE_FETCH_OPS	32.0
/* ... and of its visibility alone, the vet of a row that decodes no cell (0.25 us warm) */
#define SIFT_TABLE_VET_OPS		8.0
/*
 * the operators of the test of a row by a pattern (LIKE, ILIKE, a regular expression) that PostgreSQL's executor runs, which it prices as one: 60 to 110 ns warm, of which this is the 50 ns
 * PostgreSQL's sequential scan of the same rows is charged for (0.044 for a heap row of 70 ns); an array containment or overlap of an int[] column measures 38 to 47 ns on the scan
 */
#define SIFT_PG_PATTERN_OPS		12.0
#define SIFT_PG_ARRAY_MATCH_OPS	9.0
/* a level of the binary search of the constants of an IN list a row is tested against (5.8 ns warm, the branch of each level mispredicted), and the span of the values of a chunk below which the test is a bitmap (SET_BITMAP_BITS of col/granule/cfilt/kern.c) */
#define SIFT_IN_LEVEL_OPS		2.3
#define SIFT_IN_BITMAP_SPAN		262144.0
/* the operators per 64 bytes of the image of an array a unit hashes, interns and inflates the first time it meets it (2.3 ns a byte for text elements, 1.1 for integers, warm) */
#define SIFT_ARRAY_INTERN_OPS	45.0
/* the operators of a row a qual PostgreSQL evaluates reads an array of: the image of the row looked up in the batch and its entry resolved to the array (about 170 instructions); a scan of
 * 100,000 rows that tests `tags @> ARRAY[5]` so runs at 0.7 times a sequential scan of the heap with the test, and with a date range before it at 0.8 times the scan the test is beside */
#define SIFT_ARRAY_IMAGE_ROW_OPS	3.0
/* Range reconstruction allocates and assembles a PostgreSQL datum for each decoded row. */
#define SIFT_RANGE_IMAGE_ROW_OPS	6.0
/* per row an aggregate folds beyond its transition function: a generic one whose state grows with its values (internal, of no declared size: array_agg, string_agg; the value copied into the
 * state, the state grown) and a distinct value looked up in the values of its group, against a count of the same scan: 4.4 and 2 to 3.2 operators a row (array_agg of an int, warm,
 * 30,000 and 500 groups); a state of a fixed size (sum and avg of a numeric) folds for its transition function alone */
#define SIFT_GEN_STATE_OPS		3.5
#define SIFT_DISTINCT_ROW_OPS	3.0
/* the operators of a probe of the table of a dimension and of a row loaded into it, in its hash form and in its dense form (agg/star/dense.h), which neither hashes nor compares
 * a key: 21 ns less a fact row of 128, 17 ns less a row loaded of 157, measured on 50,000 fact rows and 20,000 keys */
#define SIFT_STAR_PROBE_OPS			1.0
#define SIFT_STAR_DENSE_PROBE_OPS	0.5
#define SIFT_STAR_LOAD_OPS			2.0
#define SIFT_STAR_DENSE_LOAD_OPS	1.0
/*
 * a btree scan of a table the cache holds: the descent of the index to a key (1.1 us warm: 1,400 probes of one row each ran 2.26 ms), and the visit of a page of the heap its next entry is on
 * (0.28 us: an entry of rows scattered over the pages took 0.52 us, one of rows that share pages 0.24 us); the entry and its row cost cpu_index_tuple_cost and cpu_tuple_cost
 */
#define SIFT_INDEX_DESCENT_OPS	27.0
#define SIFT_HEAP_VISIT_OPS		7.0
/*
 * a run of the plan of a sub-select for one key, beyond the probe of its index: its LIMIT and scans started again and its row projected (2.8 us a key warm in all, against 4.7 ms for the table
 * of 20,000 rows read whole), and a comparison of two strings under a collation other than C at each level of a descent (4.4 us a key under an ICU collation)
 */
#define SIFT_SUBSELECT_RUN_OPS	60.0
#define SIFT_COLLATE_CMP_OPS	3.0
/*
 * a lateral jsonb_each / jsonb_to_recordset call of a row (0.59 us warm: 100,000 calls of one pair ran 74 ms beyond the scan, against 5.5 ns an operator), and each pair it emits beyond its
 * tuple (0.15 us: 3 and 12 pairs a call ran 100 and 240 ms)
 */
#define SIFT_JSONB_UNNEST_CALL_OPS	107.0
#define SIFT_JSONB_UNNEST_ROW_OPS	23.0

typedef struct SiftCostInputs
{
	double		g_eff;			/* granules left by the zone maps and the primary index */
	double		b_dec;			/* bytes decoded from the columns the query reads, over those granules */
	double		b_io;			/* bytes those columns take in storage over the same granules: what a page read costs (b_dec when nothing is stored smaller) */
	double		n_groups;		/* output groups (estimate_num_groups), >= 1 */
	double		f_join;			/* fanout of the star-schema lookups, >= 1 (1: one table) */
	double		r_bw_cpu;		/* cpu_operator_costs per 64 bytes decoded (12: about 2.7 GB/s, what a warm scan of a column of numbers measures) */
	double		f_cold;			/* share of those bytes that is not in shared buffers or the cache of the operating system, and costs a page read */
	double		n_ship;			/* records the workers hand to the merge when they ship more than the groups (a count(DISTINCT) ships its values), else 0 */
	Cost		qual_row;		/* what the tests of a row decoded cost beyond its decode: the quals PostgreSQL's executor runs (agg/qual/pg.h), the search of an IN list */
} SiftCostInputs;

#define SIFT_COST_R_BW_CPU		12.0
/* the work of a byte of an array image a granule interns as a new dictionary entry over a byte of a column of numbers: its zstd frame inflated, 3.3 ns a byte warm against 0.37 */
#define SIFT_IMAGE_INFLATE		9.0

/* The share of the pages of a relation that is neither in shared buffers nor in the cache of the operating system (effective_cache_size): what f_cold is for a scan of it */
extern double sift_agg_cold_share(double pages);

/* The operators (cpu_operator_cost units) the scan spends decoding the bytes and aggregating the rows, before the page reads and the lookups */
extern void sift_agg_estimate_cost(const SiftCostInputs *in, double selectivity, bool is_preagg, bool is_streaming,
								   double fixed_cost, int n_workers, Cost *startup_out, Cost *total_out);

/*
 * The number of workers (0: serial) that prices lowest, at most max_workers; startup and total are those of the choice.
 * fixed_cost is what the scan pays before its first row and no worker shortens: the open of its indexes, the plans and the lookup tables of its joins.
 */
extern int	sift_agg_choose_workers(const SiftCostInputs *in, double selectivity, bool is_preagg, bool is_streaming,
									double fixed_cost, int max_workers, Cost *startup_out, Cost *total_out);

#endif							/* SIFT_AGG_COST_MODEL_H */
