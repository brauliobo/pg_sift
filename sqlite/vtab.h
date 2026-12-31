/*
 * vtab.h - the state of a virtual table and of its cursors, shared by vtab.c (the module, with content.c, cursor.c and write.c:
 * see vtab_int.h), auxfn.c (snippets) and auxfn_facets.c (facets) and pscan.c (parallel scans).
 */
#ifndef SQVTAB_H
#define SQVTAB_H

#include "api.h"

#include "bm25/runs.h"

typedef enum SqContent
{
	SQ_CONTENT_INTERNAL,				/* <t>_content holds the text (the default) */
	SQ_CONTENT_EXTERNAL,				/* content='tbl': the text is read from the user's table */
	SQ_CONTENT_NONE						/* content='': only the index */
} SqContent;

typedef struct SqVtab SqVtab;

/* What one SQLite connection knows of its sift tables; SQLite's connection mutex protects it */
typedef struct SqConn
{
	sqlite3    *db;
	SqVtab	   *tables;
	struct SqConn *next_loaded;
} SqConn;

struct SqVtab
{
	sqlite3_vtab base;
	SqConn	   *conn;
	sqlite3    *db;
	char	   *schema;
	char	   *name;
	int			ncols;
	char	  **cols;
	SqStore    *st;
	SqOptions	opts;
	SqContent	content;
	char	   *ext_table;				/* content='tbl' */
	char	   *ext_rowid;				/* content_rowid, "rowid" by default */
	int			chunk_bytes;
	int			cache_kib;
	int			automerge;				/* segments of a tier that trigger a merge after a flush, 0 = never */
	int64_t		pending_postings;		/* the buffer is written as a segment above this */
	int			parallel;				/* threads of a scan, below 2 = serial */
	int64_t		par_scans;				/* scans that ran in parallel */
	MemoryContext acx;					/* analyzer */
	SiftAnalyzer *analyzer;
	SqInv	   *pend;					/* documents not yet in a segment */
	int			ncursors;
	bool		in_txn;
	sqlite3_stmt *rowstmt;				/* reusable SELECT of one content row */
	sqlite3_stmt *ins_stmt,				/* the INSERT, UPDATE and DELETE of one row of the internal content table: prepared once */
			   *upd_stmt,
			   *del_stmt;
	SqVtab	   *next;
};

typedef struct SqQuery
{
	const char *text;
	int			len;
} SqQuery;

/* rust/crates/sift-sqlite/src/sys/search.rs: the matches of queries, in rowid order or only their number */
typedef struct SqSearch SqSearch;

typedef struct SqSearchCall
{
	SqVtab	   *vt;
	SqStore    *st;
	const SiftSegEntry *segs;
	size_t		nsegs;
	const SqQuery *queries;
	size_t		nqueries;
	const char *name;
	const char *stemmer;
	const char *fields;
	size_t		budget;
	uint32		blocks;
	int			parallel;
	int			prefix_len;
	bool		case_fold;
	bool		accent_fold;
	bool		keyword;
} SqSearchCall;

extern void sq_search_call(SqVtab *vt, const SqQuery *queries, int n, SqSearchCall *call);
extern SiftKey sq_search_cursor(SqSearch **search, const SqSearchCall *call, SqFailure *failure);
extern uint64 sq_search_count(const SqSearchCall *call, uint32 *next, uint32 end, uint64 *count, SqFailure *failure);
extern bool sq_count_in_parallel(const SqSearchCall *call, uint64 *count, SqFailure *failure);

typedef struct SqHit
{
	int64_t		rowid;
	float4		score;
} SqHit;

typedef struct SqCursor
{
	sqlite3_vtab_cursor base;
	SqVtab	   *vt;
	MemoryContext cx;
	enum {SC_EOF, SC_RANK, SC_ITER, SC_ROWS} mode;
	SiftIndexState *state;
	SiftPlan   *plan;
	SiftRanker *ranker;
	SqSearch   *search;
	SqQuery    *texts;					/* the MATCH queries */
	SiftQuery **qs;						/* analyzed, for a ranked scan and for sift_highlight and sift_snippet */
	int			nqs;
	struct SqMatchIndex *mi;			/* what sift_highlight and sift_snippet look tokens up in, made by the first call of the scan */
	SqHit	   *hits;					/* a ranked scan that ran on worker threads: its result */
	int64_t		nhits,
				hitpos;
	int64_t		rowid;
	double		score;
	sqlite3_stmt *rows;
	sqlite3_stmt *row;					/* content row of the current rowid */
	bool		eof;
} SqCursor;

extern const sqlite3_module sq_sift_module;

/* The call context every entry point works in, and the error to SQLite's */
extern MemoryContext sq_enter(void);
extern void sq_leave(MemoryContext old);

extern bool sq_vt_verify(void *arg, ItemPointer tid, bool want_doc, text **doc);
extern SqVtab *sq_find_table(SqConn *conn, const char *name);
extern void sq_vt_flush(SqVtab *vt, bool automerge);
extern SiftAnalyzer *sq_vt_analyzer(SqVtab *vt);

/* The text of column col (-1: all columns joined by a space) of the document, NULL when the table keeps none */
extern char *sq_vt_doc_text(SqVtab *vt, int64_t rowid, int col, int *len);

/* cursor.c */
extern void sq_analyze_queries(SqCursor *c);

/* auxfn.c */
extern int	sq_aux_init(sqlite3 *db, SqConn *conn);
/* rust/crates/sift-sqlite/src/sys/engine.rs */
extern int	sq_facets_init(const sqlite3_api_routines *api, sqlite3 *db, SqConn *conn);
extern int	sq_aux_find_function(sqlite3_vtab *pVtab, int nArg, const char *zName,
								 void (**pxFunc) (sqlite3_context *, int, sqlite3_value **), void **ppArg);

/* pscan.c */
extern int	sq_par_available(SqVtab *vt, SiftPlan *plan, const SqQuery *q, int nq);
/* plan: the bound plan of the query, which every participant scores from (exported, not bound again) */
extern SqHit *sq_par_rank(SqVtab *vt, const SiftPlan *plan, const SqQuery *q, int nq, int64_t k, int64_t *nhits);

#endif							/* SQVTAB_H */
