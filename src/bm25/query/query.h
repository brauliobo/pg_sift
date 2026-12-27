#ifndef SIFT_QUERY_H
#define SIFT_QUERY_H
#include "bm25/analyze/analyze.h"
#define SIFT_QUERY_MAX_BYTES	(256 * 1024)
#define SIFT_QUERY_ANY_MAX_BYTES (1024 * 1024)
#define SIFT_MAX_BOOST			1e18
#define SIFT_MAX_REGEX_BYTES	1000	/* as Elasticsearch's max_regex_length */
typedef enum SiftQKind
{
	SQ_TERM,					/* analyzed term */
	SQ_PREFIX,					/* folded literal prefix: foo* */
	SQ_WILDCARD,				/* folded pattern with * and ? */
	SQ_REGEX,					/* POSIX ARE, whole-term match */
	SQ_FUZZY,					/* term~1 / term~2 */
	SQ_PHRASE,					/* analyzed terms, adjacency rechecked */
	SQ_ALL,						/* matches every document with a value: NOT of nothing */
	SQ_AND,
	SQ_OR,
	SQ_NOT,
	SQ_NOTHING					/* matches no document */
} SiftQKind;
typedef struct SiftQNode
{
	SiftQKind	kind;
	float4		boost;			/* 1.0 unless ^n given */
	int			loc;			/* 1-based char position in the source */
	int			fuzzy;			/* SQ_FUZZY: 1 or 2 */
	char	   *text;			/* leaf text (NUL-terminated, length textlen) */
	int			textlen;
	int			nterms;			/* SQ_PHRASE: analyzed terms */
	char	  **terms;
	int		   *termlens;
	int		   *offs;			/* SQ_PHRASE: position of term i from the first (stop words take one); NULL: the terms are adjacent */
	int			nchild;			/* SQ_AND / SQ_OR / SQ_NOT */
	struct SiftQNode **child;
	char	   *fieldname;		/* name: qualifier of a leaf or group, else NULL */
	uint8		field;			/* analyzed leaves: the index field it searches (1..), 0 = all text */
	bool		gram;			/* analyzed SQ_PREFIX of at most the index's prefix_index characters: the term SEP text */
	int			leafno;			/* analyzed leaves: canonical number, else -1 */
	void	   *re;				/* analyzed SQ_REGEX: compiled regex_t */
	int			headlen;		/* analyzed SQ_FUZZY: bytes of the first character, which a term must share */
	pg_wchar   *tail;			/* analyzed SQ_FUZZY: the characters after it, widened once */
	int			ntail;
} SiftQNode;
typedef struct SiftQuery
{
	SiftQNode  *root;
	int			nleaves;
	bool		analyzed;
	bool		needs_recheck;	/* contains a phrase */
} SiftQuery;
extern SiftQuery *sift_query_parse(const char *src, int len);
extern SiftQuery *sift_query_analyze(const SiftQuery *raw, SiftAnalyzer *a);
extern char *sift_query_deparse(const SiftQuery *q);
extern bool sift_query_leaf_match(const SiftQNode *leaf, const char *term, int len);
extern bool sift_query_match_doc(const SiftQuery *q, SiftAnalyzer *a,
								 const char *text, int len);
extern bool sift_query_recheck_doc(const SiftQuery *q, SiftAnalyzer *a,
								   const char *text, int len);
#include "core/sift.h"
typedef struct SiftPageMatch
{
	BlockNumber blk;
	uint64		offmask[SIFT_OFFMASK_WORDS];
	uint64		sure[SIFT_OFFMASK_WORDS];	/* subset of offmask, only with recheck */
	uint64		attr_sure[SIFT_OFFMASK_WORDS];
	bool		recheck;
} SiftPageMatch;
static inline bool
sift_page_sure(const SiftPageMatch *pm, int off)
{
	return pm->sure[(off - 1) / 64] >> ((off - 1) % 64) & 1;
}
typedef struct SiftMatchIter SiftMatchIter;
#endif							/* SIFT_QUERY_H */
