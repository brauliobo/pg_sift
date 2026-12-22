/*
 * bm25/analyze/analyze.h - document and query analysis (tokenize, fold, stem, hash).
 *
 * Tokenization rules (deterministic, Unicode 16.0 tables frozen in
 * bm25/analyze/tables.h, independent of the PostgreSQL Unicode version):
 * - A word token is a maximal run of letters (L*), numbers (N*) and combining
 *   marks (M*). Everything else separates: punctuation, symbols, spaces,
 *   apostrophes, hyphens, underscores, periods ("don't" -> don, t; "e-mail" ->
 *   e, mail; "3.14" -> 3, 14).
 * - Han ideographs and Hiragana are one token per character; other scripts
 *   without spaces (Thai, Khmer, ...) form runs like any word.
 * - Each emoji (Extended_Pictographic from U+2190 up) is one token; a pair of
 *   regional indicators (a flag) is one token. Following combining marks and
 *   default ignorables (VS16, skin tones, ZWJ) attach to the emoji and are
 *   dropped, so a ZWJ sequence yields one token per pictograph.
 * - Default ignorables (soft hyphen, ZWJ, ZWNJ, variation selectors, bidi
 *   controls) are dropped and do not break words. U+200B ZERO WIDTH SPACE
 *   separates.
 * - Invalid UTF-8 bytes separate (PostgreSQL rules: no overlongs, surrogates
 *   or code points above U+10FFFF). In SQL_ASCII databases bytes >= 0x80 are
 *   opaque letters. Other server encodings are rejected.
 *
 * Folding is per code point. case_fold: full Unicode case folding
 * (CaseFolding.txt C+F, "Straße" -> "strasse"). accent_fold: NFKC
 * compatibility folding (full-width, ligatures, superscripts) plus removal of
 * Latin, Greek, Cyrillic, Hebrew and Arabic diacritics, and stroke letters
 * (ø, ł, đ, æ, œ, þ, ı) mapped to their base. Cyrillic breve is kept (й, ў);
 * Indic vowel signs and kana voicing marks are kept. Compatibility mappings
 * producing non-letters (½) are not applied. A folding is only applied if it
 * keeps the token's shape (letters fold to letters and marks, marks to marks
 * or nothing, an ideograph to one ideograph and marks); otherwise the
 * character is kept as written (ŉ, ゟ). With both off ("preserve") text is
 * kept as written. Inputs are assumed NFC: decomposed sequences fold per code
 * point.
 *
 * A folded token over SIFT_MAX_TERM_BYTES is its first SIFT_TERM_HEAD bytes (cut at a character
 * boundary), U+FFFF and a 64-bit hash of all of it, so tokens that share their start stay apart; it is not
 * stemmed. Other folded tokens are stemmed to a fixpoint. Tokens that fold to nothing are dropped and take
 * no position.
 *
 * Invariant, for every configuration: each emitted token t analyzes to
 * exactly [t], so typing a document term finds it and canonical query forms
 * are fixpoints (checked exhaustively by tools/analyze `harness invariant`).
 *
 * Index and query sides must use the same SiftAnalyzerConfig; its hash
 * (which includes SIFT_ANALYZER_VERSION) is stored in the metapage.
 */
#ifndef SIFT_ANALYZE_H
#define SIFT_ANALYZE_H

#include "core/sift.h"

/* Bump on any change to tokenization, folding, stemming or hashing output */
#define SIFT_ANALYZER_VERSION	2

/*
 * The positions of the tokens after a SIFT_FIELD_SEP skip this many: wider than any phrase, so that no phrase, with or without stop words
 * between its terms, is held across the boundary of two sections of a text of an index with fields
 */
#define SIFT_FIELD_GAP	65536

/* A term over SIFT_MAX_TERM_BYTES: SIFT_TERM_HEAD bytes of its start, then U+FFFF and 16 hex digits of a hash (SIFT_TERM_TAIL bytes) */
#define SIFT_TERM_TAIL	(3 + 16)
#define SIFT_TERM_HEAD	(SIFT_MAX_TERM_BYTES - SIFT_TERM_TAIL)

typedef enum SiftStemmer
{
	SIFT_STEM_NONE = 0,
	SIFT_STEM_EN,				/* Snowball English (Porter2) */
	SIFT_STEM_TS,				/* the dictionaries of a PostgreSQL text search configuration (cfg->tsconfig) */
	SIFT_STEM_COUNT
} SiftStemmer;

typedef struct SiftAnalyzerConfig
{
	bool		case_fold;
	bool		accent_fold;
	uint8		stemmer;		/* SiftStemmer */
	uint8		prefix_len;		/* the bag also holds the first 1..prefix_len characters of every word, SEP prefix */
	uint8		nfields;		/* the bag also holds the words of the first nfields sections apart (SIFT_FIELD_BYTE) */
	char		field_names[SIFT_FIELDS_BYTES];	/* their names, comma separated; not part of the hash */
	char		tsconfig[SIFT_TSCONFIG_BYTES];	/* stemmer SIFT_STEM_TS: the text search configuration, as written in the option */
	bool		keyword;		/* the whole text, folded, is the only token (none when it folds to nothing) */
	uint32		hash;			/* of the version and the fields above (prefix_len, nfields, keyword only when set) */
} SiftAnalyzerConfig;

/* A token in a document token stream; str points into analyzer memory */
typedef struct SiftToken
{
	const char *str;
	uint16		len;
	uint32		pos;			/* token ordinal, 0-based */
	uint32		start;			/* byte offsets into the source text */
	uint32		end;
} SiftToken;

typedef struct SiftAnalyzer SiftAnalyzer;

typedef void (*SiftTextRead)(void *arg, int offset, uint8 *dst, int len);
typedef void (*SiftTermEmit)(void *arg, const char *term, int len, uint32 pos, bool positioned);

extern uint32 sift_analyze_source(SiftAnalyzer *a, int len, SiftTextRead read, void *source,
								 uint8 *buf, int capacity, SiftTermEmit emit, void *arg);

/* A distinct term of a document with its frequency */
typedef struct SiftTermFreq
{
	const char *term;
	uint16		len;
	uint8		tf;				/* saturated at SIFT_MAX_TF */
	uint32		hash;			/* sift_term_hash(term, len) */
	const uint8 *pos;			/* word terms with positions enabled: the occurrences, see sift_analyze_doc; else NULL */
	uint32		poslen;			/* bytes at pos */
	uint32		ref;			/* the inverted buffer's lookup of the term, see sift_inv_admit */
} SiftTermFreq;

/* Cursor of sift_analyze_next(); fields are private */
typedef struct SiftTokenStream
{
	const char *text;
	int			len;
	int			off;
	uint32		pos;
} SiftTokenStream;


/* Sets all fields including the hash */
extern void sift_analyzer_config_set(SiftAnalyzerConfig *cfg, bool case_fold, bool accent_fold,
									 SiftStemmer stemmer);

/* Sets the prefix terms and the fields (set clears them) and refreshes the hash */
extern void sift_analyzer_config_set_synthetic(SiftAnalyzerConfig *cfg, int prefix_len, const char *fields);

/*
 * Keyword analyzer (facets): a text is one token, folded like a word (case_fold / accent_fold; with
 * both off it is kept byte for byte) and never stemmed. Empty text, or text that folds to nothing,
 * has no token; one longer than SIFT_MAX_TERM_BYTES is its start, U+FFFF and a 64-bit hash of all of it
 * (distinct values stay apart). Refreshes the hash.
 */
extern void sift_analyzer_config_set_keyword(SiftAnalyzerConfig *cfg, bool keyword);

/* Longest indexed word prefix of the analyzer's index, 0 when none */
extern int	sift_analyzer_prefix_len(const SiftAnalyzer *a);

/* The field called name (len bytes, case insensitive): 1.., 0 when the index has none of that name; the number of fields */
extern int	sift_analyzer_field(const SiftAnalyzer *a, const char *name, int len);
extern int	sift_analyzer_nfields(const SiftAnalyzer *a);
extern const char *sift_analyzer_field_names(const SiftAnalyzer *a);

/* Do the analyzers answer every query alike? The prefix terms only speed short prefixes up */
extern bool sift_analyzer_config_agrees(const SiftAnalyzerConfig *a, const SiftAnalyzerConfig *b);

/*
 * The term of the word (n bytes) in a field: the field byte and the word, or, when that exceeds a term, the field byte and the
 * word as a term of SIFT_TERM_HEAD - 1 bytes of its start, U+FFFF and its hash. Writes at most SIFT_MAX_TERM_BYTES to dst; returns them.
 */
extern int	sift_term_encode_field(char *dst, int field, const char *word, int n);

/* Reloption validator: lowercase identifiers separated by commas, at most SIFT_MAX_FIELDS */
extern void sift_analyze_validate_fields(const char *names);
/* Registers the tokenizer SIMD dispatch rebind */
extern void sift_analyze_init(void);

/* The next name of a list of field names, its length in *len; *s starts at the list (NULL for an empty one) and moves past the name and its comma */
static inline bool
sift_fields_next(const char **s, const char **name, int *len)
{
	if (*s == NULL)
		return false;
	*name = *s;
	*len = strcspn(*s, ",");
	*s = (*s)[*len] ? *s + *len + 1 : NULL;
	return true;
}

/* Default config: folding on, no stemming */
extern void sift_analyzer_config_default(SiftAnalyzerConfig *cfg);
extern void sift_analyzer_config_from_options(const SiftOptions *opts, SiftAnalyzerConfig *cfg);
extern SiftTermFreq *sift_analyzer_spare_terms(SiftAnalyzer *a, size_t n);
extern int	sift_analyzer_expand_prefixes(SiftAnalyzer *a, const SiftTermFreq *in, int nterms, SiftTermFreq **out);
extern void sift_analyzer_config_from_index(Relation index, SiftAnalyzerConfig *cfg);
extern void sift_analyzer_config_with_fields(const SiftOptions *opts, const char *fields, SiftAnalyzerConfig *cfg);

/*
 * Stemmer by name: "" or "none", "en" / "english" / "english_stem". Raises
 * ERRCODE_INVALID_PARAMETER_VALUE for unknown names.
 */
extern SiftStemmer sift_analyze_stemmer(const char *name);

/* Sets accent folding and refreshes the hash */
extern void sift_analyzer_config_set_accent_fold(SiftAnalyzerConfig *cfg, bool accent_fold);

/* Sets the stemmer by name: "", "none", "en" or a text search configuration (stemmer SIFT_STEM_TS) and refreshes the hash */
extern void sift_analyzer_config_set_stemmer(SiftAnalyzerConfig *cfg, const char *name);

/*
 * The dictionaries of a text search configuration for words (PostgreSQL parser token types asciiword, word, numword). sift_ts_stem
 * rewrites w[0..len) in place like a stemmer and returns the new length; 0: the word is dropped (no dictionary of the configuration
 * knows it); -1: a stop word, dropped but it keeps its position.
 */
typedef struct SiftTsStem SiftTsStem;
extern SiftTsStem *sift_ts_open(const char *config, MemoryContext mcxt);
extern void sift_ts_begin(SiftTsStem *ts);
extern int	sift_ts_stem(SiftTsStem *ts, char *w, int len);

/* Reloption validator form of sift_analyze_stemmer */
extern void sift_analyze_validate_stemmer(const char *name);

/*
 * The analyzer owns reusable buffers allocated in mcxt. Results of the
 * functions below stay valid until the next call on the same analyzer or
 * sift_analyzer_reset(). Raises ERRCODE_FEATURE_NOT_SUPPORTED unless the
 * database encoding is UTF8 or SQL_ASCII.
 */
extern SiftAnalyzer *sift_analyzer_create(const SiftAnalyzerConfig *cfg, MemoryContext mcxt);

/* Invalidates results and frees buffers grown past a working-set size */
extern void sift_analyzer_set_build_budget(SiftAnalyzer *a, Size budget);
extern void sift_analyzer_reset(SiftAnalyzer *a);

/* Full token stream with positions and byte offsets (phrase, highlight, tokenize) */
extern int	sift_analyze_tokens(SiftAnalyzer *a, const char *text, int len, SiftToken **out);

/*
 * Streaming form of sift_analyze_tokens with identical results; tok->str is
 * valid until the next sift_analyze_next() on the same analyzer.
 */
extern void sift_analyze_begin(SiftTokenStream *ts, const char *text, int len);
extern bool sift_analyze_next(SiftAnalyzer *a, SiftTokenStream *ts, SiftToken *tok);

/*
 * Positions in sift_analyze_doc's bag (off by default): every word term, not the synthetic ones,
 * also carries its occurrences as a record of varints, the unit of the on-disk position streams
 * (bm25/posting/posting.h): first << 1 | (n > 1), then n - 2 when n > 1, then the n - 1 gaps minus one;
 * a position is the token's ordinal, as in sift_analyze_tokens.
 */
extern void sift_analyzer_set_positions(SiftAnalyzer *a, bool on);

/*
 * Bag of distinct terms for indexing: *out sorted by (hash, bytes), *dl =
 * token count saturated at SIFT_MAX_DL.
 */
extern int	sift_analyze_doc(SiftAnalyzer *a, const char *text, int len,
							 SiftTermFreq **out, uint32 *dl);

/*
 * The length of each of the first nfields sections of a document in a bag sift_analyze_doc made: the tf of the words that section
 * has as terms of its own (not their prefix terms), saturated at SIFT_MAX_DL. dl[nfields] is filled.
 */
extern void sift_field_dl(const SiftTermFreq *terms, int nterms, int nfields, uint16 *dl);

/*
 * Folds without tokenizing or stemming (wildcard and prefix literals): token
 * characters fold as in tokens, ignorables are dropped, everything else is
 * copied. *out is NUL-terminated.
 */
extern int	sift_analyze_fold(SiftAnalyzer *a, const char *s, int len, char **out);

/*
 * Stable term hashes, part of the on-disk format (write buffer records, blooms).
 * sift_term_hash64: an xxh64-style single-lane hash. h = K3 ^ len * K1; each
 * 8-byte little-endian word w, then the zero-padded tail if any:
 * h = rotl64(h + w * K2, 31) * K1; result murmur3 fmix64(h), with
 * K1 = 0x9E3779B185EBCA87, K2 = 0xC2B2AE3D27D4EB4F, K3 = 0x27D4EB2F165667C5.
 * sift_term_hash is its high 32 bits.
 */
extern uint64 sift_term_hash64(const char *term, int len);
extern uint32 sift_term_hash(const char *term, int len);

/*
 * Stemmers rewrite w[0..len) in place and return the new length, never longer
 * than len. They only stem tokens made of lowercase ASCII letters, digits and
 * apostrophes; others are returned unchanged.
 */
extern int	sift_analyze_stem_en(char *w, int len);

#endif							/* SIFT_ANALYZE_H */
