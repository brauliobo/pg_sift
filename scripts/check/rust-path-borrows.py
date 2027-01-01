import json
import re
import subprocess
import sys
from pathlib import Path

src = Path(__file__).resolve().parents[2] / "rust/crates/sift-pg-agg-plan/src"
entries = {
    "plan/pb/exports/card.rs": "sift_agg_semi_paths",
    "plan/pb/exports/mod.rs": "sift_agg_rel_paths",
    "plan/host/pg/publish.rs": "sift_agg_sip_rel_paths",
}
for path in src.rglob("*.rs"):
    text = path.read_text()
    relative = path.relative_to(src).as_posix()
    if relative.startswith(("plan/node/", "plan/pb/", "plan/host/", "plan/bridge/", "ile/")):
        body = text
        if entry := entries.get(relative):
            body = re.sub(rf'(?ms)^pub (?:unsafe extern "C" )?fn {entry}\(.*?^}}', "", text)
        if re.search(r"\bRelationPaths\s*::\s*new\b", body):
            sys.exit(f"{path}: pass the path handle from the PostgreSQL hook or borrow it with inspect")
    if path != src / "plan/host/pg/publish.rs" and re.search(r"\.(partial_)?pathlist\s*\(", text):
        sys.exit(f"{path}: borrow paths through RelationPaths so publication requires exclusive access")

args = [
    "rustc", "--edition=2024", "--crate-type=lib", "--emit=metadata=-", "--error-format=json",
    "--cfg", 'feature="host-pg"', "--cfg", 'feature="testing"', "-",
]
for line in sys.stdin:
    item = json.loads(line)
    if item["reason"] == "compiler-artifact" and not item["profile"]["test"]:
        for file in item["filenames"]:
            if file.endswith((".rmeta", ".so", ".dylib")):
                args.extend(["--extern", f"{item['target']['name']}={file}", "-L", f"dependency={Path(file).parent}"])

source = (src / "lib.rs").read_text() + """
use plan::host::pg::{PathCandidate, RelationPaths};
use plan::host::rewrite::set::ScanPlan;
use sift_pg_base::pg::{borrow::PgListRef, build::PgListBuf, planning::Planning};
"""
signature = """fn CASE<'p>(candidate: PathCandidate<'p>, lists: &mut RelationPaths<'p>,
    scan: &mut ScanPlan<'p>, plan: Planning<'p>) -> Result<(), sift_host::SiftError> {
    BODY
    Ok(())
}
"""
cases = [
    ("accepted", None, "let _ = candidate.path().rows(); candidate.publish(lists)?;"),
    ("rebuild", "E0624", "let _ = RelationPaths::new(lists.relation());"),
    ("shared", "E0308", "RelationPaths::inspect(lists.relation(), |read| candidate.publish(read))?;"),
    ("borrowed", "E0505", "let path = candidate.path(); candidate.publish(lists)?; let _ = path.rows();"),
    ("consumed", "E0382", "candidate.publish(lists)?; let _ = candidate.path();"),
    ("regular", "E0502", "let p = lists.paths().get(0); candidate.publish(lists)?; std::hint::black_box(p);"),
    ("partial", "E0502", "let p = lists.partial().get(0); candidate.publish(lists)?; std::hint::black_box(p);"),
    ("detach", "E0502", "let p = lists.paths().get(0); let _ = lists.detach(0)?; std::hint::black_box(p);"),
    ("wrapped", "E0382", "candidate.publish_or_wrap(lists, |_| Ok(None))?; let _ = candidate.path();"),
    ("temporary", "E0597", "let tmp = PgListBuf::new_in(plan.memory()); scan.output(PgListRef::NIL, tmp.list());"),
]
for group in [cases[:1], cases[1:]]:
    text = source
    expected = {}
    for name, code, body in group:
        if code:
            expected[text.count("\n") + 3] = code
        text += signature.replace("CASE", name).replace("BODY", body)
    run = subprocess.run(args, cwd=src, input=text, text=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    diagnostics = [json.loads(line) for line in run.stderr.splitlines()]
    errors = [d for d in diagnostics if d["level"] == "error" and d.get("spans")]
    actual = {span["line_start"]: d["code"]["code"] if d.get("code") else None
              for d in errors for span in d["spans"] if span["is_primary"]}
    if actual != expected or run.returncode != int(bool(expected)):
        reason = "".join(d.get("rendered", "") for d in diagnostics if d.get("level") == "error")
        sys.exit(f"Expected {expected}, received {actual}\n{reason}")
    for name, code, body in group:
        print(name, code or "pass", body, flush=True)
