-- What the workers of a parallel build saw of their rows is merged into the codecs that all of them use, and these
-- survive the way through shared memory.
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SELECT fact, sift._test_build_codecs(at::int4) AS value FROM unnest(ARRAY[
    'rows', 'few integers have a range and are counted', 'distinct', 'least', 'greatest', 'not null',
    'many integers have a range only', 'least', 'greatest',
    'words have a value of another type and fit a dictionary', 'words have codes',
    'a key is there in some rows and not in others', 'too many names for a dictionary',
    'rows with alpha', 'rows with beta', 'rows with delta', 'rows with gamma',
    'words in the copy', 'the copy has no codes for names', 'code of gamma in the copy', 'nothing else'
]) WITH ORDINALITY AS facts (fact, at) ORDER BY at;
DROP EXTENSION pg_sift_test, pg_sift;
