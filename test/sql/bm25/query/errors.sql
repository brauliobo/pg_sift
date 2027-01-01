-- SiftQL errors: precise 1-based character positions, syntax vs limit codes
\set VERBOSITY terse

SELECT sift.parse_query('a OR (b');
SELECT sift.parse_query(repeat('a ', 65536));

CREATE FUNCTION perr(q text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
	RETURN 'ok: ' || sift.parse_query(q);
EXCEPTION WHEN syntax_error OR program_limit_exceeded THEN
	RETURN sqlstate || ': ' || sqlerrm;
END $$;

-- syntax errors
SELECT q, perr(q) FROM (VALUES
	(''), ('   '), (E'\t\n'), ('a OR'), ('OR a'), ('AND a'), ('a AND'), ('a OR OR b'),
	('a AND AND b'), ('a AND OR b'), ('NOT'), ('a NOT'), ('a NOT NOT'), ('NOT a'),
	('NOT a NOT b'), ('a OR NOT b'), ('(NOT a) OR b'), ('x (NOT b NOT c)^2'),
	('NOT (a b)'), ('(a'), ('a)'), ('a))'), ('()'), ('(a OR)'), ('{}'), ('{a'), ('a}'),
	('{a "b"}'), ('{a (b)}'), ('{a OR b}'), ('{a NOT b}'), ('{a^2}'), ('{{a}}'),
	('"abc'), ('a "b'), ('/abc'), ('//'), ('a\'), ('"a\'), ('/a\/'),
	('a ^2'), ('^2'), ('a^'), ('a^x'), ('a^2x'), ('a^-1'), ('a^+1'), ('a^2^3'),
	('a^1e'), ('a^.'), ('a^1..2'), ('a^2~'), ('"a"^'), ('~a'), ('a ~1'), ('a~3'),
	('a~0'), ('a~12'), ('a~x'), ('a~~'), ('"a"~2'), ('(a)~1'), ('/a/~'), ('a*~'),
	('a?~2'), ('*'), ('?'), ('*?*'), ('a OR *'), ('/a(/'), ('/a)|(b/'), ('/[a/'),
	('/a{2,1}/'), ('/(?q)a/'), ('/***=a/'), ('/\/'), ('x /a(/^2')
) v(q);

-- positions count characters, not bytes
SELECT q, perr(q) FROM (VALUES
	('ünïcödé "ok'), ('жук OR'), ('日本 語 )'), ('ü^x'), ('éé~5')
) v(q);

-- limits
SELECT q, perr(q) FROM (VALUES
	('a^1e18'), ('a^1e19'), ('a^99999999999999999999999999999999999999999'),
	('(a^1e9)^1e9'), ('(a^1e9)^1e10'), ('((a^10)^10)^1e17')
) v(q);
SELECT perr(repeat('(', 1024) || 'a' || repeat(')', 1024)) AS depth_1024;
SELECT perr(repeat('(', 1025) || 'a' || repeat(')', 1025)) AS depth_1025;
-- groups that the limit allows and the stack does not
SET max_stack_depth = '100kB';
SELECT sift.parse_query(repeat('(a OR b NOT ', 1000) || 'a' || repeat(')', 1000)) AS small_stack;
\echo :SQLSTATE
RESET max_stack_depth;
SELECT perr(repeat('a ', 65535)) LIKE 'ok: a^65535' AS leaves_65535;
SELECT perr(repeat('a ', 65536)) AS leaves_65536;
SELECT perr('{' || repeat('a ', 65536) || '}') AS brace_leaves;
SELECT perr('"' || repeat('w ', 32) || '"') LIKE 'ok: %' AS phrase_32;
SELECT perr('x "' || repeat('w ', 4096) || '"') LIKE 'ok: x AND "w w%' AS phrase_4096;
SELECT perr('x "' || repeat('w ', 4097) || '"') AS phrase_4097;
SELECT perr('x ' || repeat('w-', 4097)) AS word_phrase_4097;

-- hostile input fails fast and cleanly
SELECT perr(repeat('(', 1000000)) AS deep_parens;
SELECT perr(repeat('{', 100000)) AS deep_braces;
SELECT perr(repeat('NOT ', 60000) || 'a b') AS not_chain;
SELECT perr(repeat('x', 1000000)) AS huge_term;
SELECT perr(repeat('x', 262144)) AS max_size_term;
SELECT perr(repeat('a OR ', 52428)) AS huge_or;
SELECT perr(repeat('"', 99999)) AS quotes;
SELECT perr(repeat('\', 99999)) AS backslashes;
SELECT perr(repeat('/a(', 1000) || '/') AS regex_garbage;
SELECT perr(E'\x01\x02\x03\x7f') AS only_control;
SELECT perr(repeat('a^1', 1000)) AS boost_chain;
SELECT perr(repeat('a*', 100000)) AS wildcard_soup;
SELECT perr('x ' || repeat('a?', 128)) AS wildcard_256_bytes, perr('x OR ' || repeat('a?', 127)) LIKE 'ok: x OR a?%' AS wildcard_254_bytes;

-- regular expressions: at most 1000 bytes, complexity bounded by the engine
SELECT length(perr('/' || repeat('(a|', 249) || 'bcde' || repeat(')', 249) || '/')) AS regex_1000;
SELECT perr('/' || repeat('(a|', 249) || 'bcdef' || repeat(')', 249) || '/') AS regex_1001;
SELECT perr('/' || repeat('((a{1,100}){1,100}){1,100}', 3) || '/') AS regex_too_complex;

-- fields: a name the index lacks lists the fields it has; without fields a colon is text
CREATE TABLE qe (t text);
CREATE INDEX qe_idx ON qe USING sift (t) WITH (fields = 'name,city');
CREATE FUNCTION ferr(q text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
	RETURN 'ok: ' || sift.parse_query(q, 'qe_idx'::regclass);
EXCEPTION WHEN syntax_error OR program_limit_exceeded THEN
	RETURN sqlstate || ': ' || sqlerrm;
END $$;
SELECT q, ferr(q) FROM (VALUES
	('name:a'), ('nope:a'), ('nope:(a b)'), ('name:(a nope:b)'), ('x NOT nope:a'), ('name:{a nope:b}'), ('name:(a "b c")'), ('name:{/a/}'),
	('name:(a (b OR nope:c))^2'), ('Name:a')
) v(q);
SELECT q, perr(q) FROM (VALUES
	('name:a'), ('name:(a b)'), ('name:{a b}'), ('NOT name:(a b)'), ('x name:(a OR b)^2'), ('name:("a b" c)'), ('name:(a /b/)')
) v(q);
DROP TABLE qe;
DROP FUNCTION ferr;
DROP FUNCTION perr;
