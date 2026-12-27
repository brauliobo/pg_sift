#ifndef SIFT_AGG_GPU_SCAN_H
#define SIFT_AGG_GPU_SCAN_H
#include "postgres.h"
#include "commands/explain.h"
#include "utils/rel.h"
#include "utils/snapshot.h"
#include "agg/engine.h"
#include "agg/vexpr/vexpr.h"
#include "agg/vk/vk.h"
#include "core/store/ops.h"
#include <stdbool.h>
#include "port/atomics.h"
#include "storage/procnumber.h"
extern PGDLLIMPORT int sift_gpu_mode;
extern PGDLLIMPORT int sift_gpu_min_rows;
extern PGDLLIMPORT char *sift_gpu_device;
extern PGDLLIMPORT int sift_gpu_cache_mb;
extern void sift_gpu_agg_init_gucs(void);
typedef enum SiftGpuMode
{
	SIFT_GPU_OFF,
	SIFT_GPU_AUTO,
	SIFT_GPU_ON
} SiftGpuMode;
typedef struct SiftAggAccIn
{
	int64		n;				/* the values folded: a count, 0 for a state that has none */
	uint64		v0;				/* the low half of an integer sum, a double sum (its bits), a minimum or maximum (a double: its bits) */
	int64		v1;				/* the high half of an integer sum */
	const uint8 *str;			/* the minimum or maximum of a text column: its bytes, which the group copies (NULL: none) */
	uint32		len;
	bool		fsum;			/* native float sum state, including aux */
	int64		aux;
} SiftAggAccIn;
typedef struct SiftAggStrIn
{
	const char *p;
	uint32		len;
} SiftAggStrIn;
extern void sift_agg_group_fold_rec(SiftAggGroup *g, const int64 *key, const SiftAggStrIn *str, uint64 key_nulls, const SiftAggAccIn *acc);
typedef struct SiftGpuIn
{
	int			col;			/* the column slot of the programs below */
	bool		negate;
	uint32		n;
	const int64 *vals;
} SiftGpuIn;
#define SIFT_GPU_ZONE_TESTS 8
typedef struct SiftGpuZoneCmp
{
	int			col;			/* the column slot */
	int			op;
	int64		val;
} SiftGpuZoneCmp;
typedef struct SiftGpuQuery
{
	Relation	rel;			/* the relation of the store: the index of a sift_col, the table of a sift_table */
	Relation	heap;			/* sift_col: its table, whose visibility map says which rows need no test; NULL for a sift_table */
	const SiftGpuOps *ops;		/* the format of the relation */
	SiftStoreSchema sch;		/* its leaf map and the kind of each leaf */
	double		live_rows;		/* the rows its parts hold that are not deleted */
	Snapshot	snap;
	const SiftAggSpec *spec;		/* NULL for a top-N */
	int			ncols;
	int			leaf[SIFT_VK_MAXCOLS];
	int8		mask_col[SIFT_VEXPR_MAX_MASKS];
	const SiftVexprProg *where;
	int			nin;
	const SiftGpuIn *in;
	int			nzone;
	SiftGpuZoneCmp zone[SIFT_GPU_ZONE_TESTS];
	const SiftVexprProg *key[SIFT_VK_MAXKEYS];
	const SiftVexprProg *arg[SIFT_VK_MAXAGGS];
	const SiftVexprProg *filter[SIFT_VK_MAXAGGS];
	const SiftVexprProg *sort;	/* top-N: the expression ordered by */
	SiftVkTopk	topk;			/* the groups: the order of the node that keeps the K best of them (k 0: all groups are wanted) */
	double		est_groups;		/* 0: not known */
	int			parallel_workers;	/* the workers the CPU plan would run besides the leader */
	const struct SiftGpuDictQual *dict;	/* the comparisons of a text column the scan makes: its programs hold a code for each (agg/gpu/scan.h), NULL for none */
} SiftGpuQuery;
struct SiftGpuPlanPriv;
typedef struct SiftGpuPlan
{
	uint32		nparts;			/* the parts of the manifest */
	uint32		ndevice;		/* ... the device reads */
	uint32		ncols;
	uint32		ngran;			/* of the parts the device reads */
	SiftVkGranule *gran;		/* the granule i of the plan has id i */
	SiftVkChunk *chunk;			/* ngran * ncols: the key of each, the rest once loaded */
	uint32	   *est_chunk;		/* per granule: the bytes its chunks take decoded on the device */
	uint64		enc_bytes;		/* the bytes of the chunks as stored, estimated, that the device must be sent when it holds none */
	uint64		rows;			/* the rows the snapshot sees in them */
	uint64		scan_rows;		/* ... in the granules the zones leave to the predicates: what the scan of the CPU reads of them */
	uint64		dead_rows;		/* the rows of their granules the snapshot sees deleted, which the device leaves out (the deletion vectors and the pending deletes) */
	int64		zmin[SIFT_VK_MAXCOLS];	/* of each column, over the granules: the least and the greatest value, and whether every granule says so and whether some holds a NULL */
	int64		zmax[SIFT_VK_MAXCOLS];
	bool		zrange[SIFT_VK_MAXCOLS];
	bool		znulls[SIFT_VK_MAXCOLS];
	bool		cpu_rest;		/* rows are left to the CPU besides the parts the device reads: a part it refuses, the slab of a partition: a result of whole groups cannot be had from the device alone */
	char		why[96];		/* why the last part the device does not read is left to the CPU */
	const SiftGpuOps *ops;		/* the format that made the plan */
	struct SiftGpuPlanPriv *priv;
} SiftGpuPlan;
typedef struct SiftGpuRun
{
	bool		used;
	char		why[160];		/* not used: why */
	double		cpu_ms;			/* what the router estimated */
	double		gpu_ms;
	SiftVkMode	kernel;
	bool		shared;			/* the worker of the server, else a device of the backend's own */
	char		device[128];
	double		pcie_gbps;
	bool		rebar;
	uint32		parts;			/* read by the device, of */
	uint32		parts_all;		/* the parts of the manifest */
	uint64		dead_rows;		/* the rows of the parts read that the snapshot sees deleted */
	uint32		granules;
	uint32		resident;
	uint32		uploaded;
	uint32		batches, partial_jobs;
	uint64		bytes_up;
	uint64		bytes_lz4;
	SiftVkTimes times;
	SiftGpuPlan *plan;
	const uint64 **retry;		/* by plan granule, allocated only after a partial result */
} SiftGpuRun;
typedef struct SiftGpuCand
{
	int64		key;			/* the integer that orders the rows (a double: its order-preserving key) */
	bool		isnull;
	uint32		part_id;
	uint64		part_gen;
	uint32		granule;		/* in the part */
	uint32		row;			/* in the granule */
} SiftGpuCand;
#define SIFT_GPU_EMIT_OPS		64
#define SIFT_GPU_EMIT_POOL		16384
typedef struct SiftGpuEmit
{
	uint32		ops[SIFT_GPU_EMIT_OPS * SIFT_VK_OP_WORDS];
	uint32		nops;
	uint32		pool[SIFT_GPU_EMIT_POOL];
	uint32		npool;
	uint32		nregs;
	uint32		nmasks;
	int			col_reg[SIFT_VK_MAXCOLS];
	int			key_slot[SIFT_VK_MAXKEYS];	/* the column slot of a key that is a plain column, else -1 */
	int			amap[SIFT_VK_MAXAGGS];	/* the aggregate of the job that is the aggregate of the spec, -1 for a COUNT(DISTINCT), which the job does not hold */
	int			dist_slot;		/* the column slot of the value the COUNT(DISTINCT) aggregates count, -1 for none */
	int			dist_reg;		/* ... and its register */
	const char *why;			/* the first reason the device cannot run the query, else NULL */
} SiftGpuEmit;
extern void sift_gpu_emit_init(SiftGpuEmit *e);
extern const char *sift_gpu_emit_agg(SiftGpuEmit *e, const SiftGpuQuery *q, SiftVkJob *job);
#define SIFT_GPU_MARGIN				1.25	/* the device must be this much faster to be chosen */
typedef struct SiftGpuCostIn
{
	SiftVkMode	mode;
	SiftVkFinish finish;		/* HASH: what is read back of the table */
	bool		fast;			/* sift_vk_job_is_fast: a program of columns and comparisons with constants */
	double		rows;
	double		scan_rows;		/* the rows the scan of the CPU reads: those of the granules the zones do not rule out */
	double		enc_bytes;		/* the stored bytes of the columns the query reads */
	double		cold_share;		/* the share of them that is not on the device, 0..1 */
	double		pcie_gbps;
	double		groups;			/* the groups of the result (dense: the slots, hash: the estimate) */
	double		table_words;	/* HASH: the words of the table of the device, which the job clears and the finish reads */
	double		dist_pairs;		/* COUNT(DISTINCT): the pairs of a group and a value the CPU keeps in a hash table (an upper bound: 0 for none) */
	int			ncols;			/* the columns the query reads */
	int			nops;			/* the operations of the program, loads included */
	int			nkeys;
	int			naggs;
	int			njobs;			/* the jobs the scan runs as, each with its own submission (the pieces the dictionaries of the parts cut it in); 0: one */
	int			parallel_workers;	/* the planner's workers; the leader is one more */
} SiftGpuCostIn;
extern double sift_gpu_cost_cpu_ms(const SiftGpuCostIn *in);
extern double sift_gpu_cost_gpu_ms(const SiftGpuCostIn *in);
#define SIFT_GPU_DICT_CMPS	4
typedef struct SiftGpuDictCmp
{
	int			slot;			/* the column slot */
	bool		ne;				/* <> (else =) */
	const char *str;
	uint32		len;
	SiftVexprNode *code;		/* the constant of the comparison */
} SiftGpuDictCmp;
typedef struct SiftGpuDictQual
{
	int			n;
	SiftGpuDictCmp cmp[SIFT_GPU_DICT_CMPS];
	const SiftVexprNode *where;	/* the tree of the WHERE of the scan, whose constants cmp names */
} SiftGpuDictQual;
typedef struct SiftGpuUnit
{
	uint32		g0;				/* the granules [g0, g1) of the plan */
	uint32		g1;
	uint32		part;			/* the first part of it: the one of a unit of a text key */
	bool		skip;			/* no row of it passes (a constant is in no dictionary of its parts): nothing to run */
	SiftVexprProg where;		/* the WHERE with the codes of the unit */
} SiftGpuUnit;
typedef struct SiftGpuUnits
{
	uint32		n;
	SiftGpuUnit *unit;
	bool		text_key;		/* a key of the groups is a text: the groups of two units are of different strings that the numbers of the keys do not tell apart */
} SiftGpuUnits;
extern SiftGpuUnits *sift_gpu_units(const SiftGpuQuery *q, const SiftGpuPlan *p, MemoryContext cx, const char **why);
extern const SiftAggStrIn *sift_gpu_key_strings(const SiftGpuQuery *q, const SiftGpuPlan *p, const SiftGpuUnits *us, const SiftGpuUnit *u, uint32 nkeys, const int *key_slot, const int64 *key,
											   uint64 nulls, SiftAggStrIn *str);
#define SIFT_GPU_SHM_NAME			"sift_gpu_shm"
#define SIFT_GPU_SLOTS				8
#define SIFT_GPU_STAGE_BYTES		((Size) 4 << 20)
typedef struct SiftGpuWireJob
{
	SiftVkMode	mode;
	uint32		ncols;
	uint32		ngran;
	uint32		nchunks;
	uint32		nops;
	uint32		npool;
	uint32		where_slot;
	uint32		nkeys;
	uint8		key_reg[SIFT_VK_MAXKEYS];
	uint32		naggs;
	SiftVkAgg	agg[SIFT_VK_MAXAGGS];
	int64		dense_kmin[2];
	uint32		dense_span[2];
	uint64		est_groups;
	uint64		tables;
	SiftVkFinish finish;
	bool		partial;
	SiftVkTopk	topk;
	uint32		topn_k;
	bool		topn_desc;
	bool		topn_nulls;
	bool		sort_float;
	uint32		sort_reg;
	uint32		max_cand;
	uint64		host_budget;
	SiftVkTabKey tab;
	uint64		chunk_off;
	uint64		gran_off;
	uint64		ops_off;
	uint64		pool_off;
	uint64		wire_bytes;
} SiftGpuWireJob;
typedef struct SiftGpuSlot
{
	pg_atomic_uint64 word;		/* generation << 32 | SiftGpuSlotState */
	pg_atomic_uint32 cancelled;	/* the generation whose backend left: the worker drops the job and frees the slot */
	uint32		owner_gen;		/* the generation owner_pid is of, written after it */
	int32		owner_pid;
	ProcNumber	owner_procno;
	uint32		kind;			/* SiftGpuReqKind */
	uint32		cache_mb;		/* what sift.gpu_cache_mb and sift.gpu_device were in the backend: the worker follows them when no job runs */
	bool		software;		/* sift.gpu = on: a software device may serve the job */
	char		device[64];
	uint32		nkeys;			/* REQ_RESIDENT */
	uint64		tables;			/* REQ_RESIDENT: SiftVkJob.tables */
	SiftGpuWireJob job;
	uint32		status;			/* SiftVkStatus or SIFT_GPU_NEED_BYTES */
	SiftVkResult res;			/* its pointers mean nothing here: acc and cand are at the start of the staging area */
	uint64		acc_bytes;
	uint64		cand_bytes;
	char		error[160];
} SiftGpuSlot;
typedef struct SiftGpuShm
{
	uint32		magic;
	uint32		version;
	pg_atomic_uint32 worker_state;	/* SiftGpuWorkerState */
	ProcNumber	worker_procno;
	pg_atomic_uint32 worker_pid;
	pg_atomic_uint64 heartbeat_us;
	pg_atomic_uint64 failed_at_us;
	pg_atomic_uint64 host_bytes;	/* the host memory the device layer holds (sift_vk_set_account) */
	pg_atomic_uint32 caps_seq;	/* odd while the worker writes caps: a backend copies them again until the sequence is even and has not moved */
	SiftVkCaps	caps;
	char		last_error[160];
	SiftGpuSlot slot[SIFT_GPU_SLOTS];
} SiftGpuShm;
#define SIFT_GPU_SHM_BYTES	(TYPEALIGN(64, sizeof(SiftGpuShm)) + (Size) SIFT_GPU_SLOTS * SIFT_GPU_STAGE_BYTES)
#endif	/* SIFT_AGG_GPU_SCAN_H */
