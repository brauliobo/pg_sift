"""Partitions: P range partitions of ROWS rows each; the size is P. A request of 51 keys touches 51 partitions whatever P is (flat: planning follows the partitions
touched, not the partitions that exist); a query over all of them is linear (planning and execution)."""
import sys, os
sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from model import Case, Query

ROWS = 500


def build(rows):
    def setup(size):
        parts = []
        for start in range(0, size, 50):
            end = min(start + 50, size)
            stmts = ''.join(f'create table t_{i} partition of t for values from ({i * rows}) to ({(i + 1) * rows});\n' for i in range(start, end))
            parts.append(f'begin;\n{stmts}commit;\n')
        return f"""create table t (k int, v int) partition by range (k);
{''.join(parts)}insert into t select i, i % 100 from generate_series(0, {size * rows - 1}) i;
vacuum freeze t;
create index ix on t using sift_col (k, v);
analyze t;"""
    return setup


GATE_ROWS = 50
KEYS = ', '.join(str(p * 8 * GATE_ROWS + 3) for p in range(51))
TOUCHED = f"select count(*) as n, sum(v) as total from t where k in ({KEYS})"


def check(size):
    return [rf"""load 'pg_sift';
begin;
{TOUCHED} \gset
select :n = 51 and :total = 153 and count(*) = 51
from pg_locks l join pg_inherits i on i.inhrelid = l.relation
where l.pid = pg_backend_pid() and i.inhparent = 't'::regclass;
commit;"""]


QUERIES = [
    Query('touched_51', lambda p: TOUCHED, 'flat', needs_sift=False),
    # information: this is PostgreSQL's own planning and scan of every partition (superlinear at 400-2000 partitions, the native plan the same), not a sift cost
    Query('all_partitions', lambda p: "select count(*), sum(v) from t", None, needs_sift=False),
]


CASES = [Case('partitions', [16, 64, 256, 1024, 4096], setup=build(ROWS), unit='partitions', quick=3, per_size=True,
              queries=[Query('one_partition', lambda p: "select count(*), sum(v) from t where k between 5 and 10", 'linear'),
                       Query('all_partitions', lambda p: "select count(*), sum(v) from t", 'linear')])]
GATE = [Case('partitions', [416, 512, 768, 1024, 2048], setup=build(GATE_ROWS), unit='partitions', per_size=True,
             queries=QUERIES, check=check)]
