//! `sift_cli`: the indexes without a server, for development, the correctness harness and measurements.
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::time::Instant;

use sift_host::SiftError;

use crate::feed::Feed;
use crate::functions::score_text;
use crate::index::Index;
use crate::query::{Hit, Query};
use crate::{files, merge, registry};

const USAGE: &str = "usage: sift_cli BASE COMMAND NAME ...
  create NAME [CFG]      CFG: lines of key=value (dpp=256 by default)
  load NAME FILE         FILE: id TAB text; every row is an insert with seq = key = id
  feed NAME FILE         FILE: seq TAB op TAB key TAB text (a drain with updates and deletes)
  topk NAME K QUERY | count NAME QUERY | matches NAME QUERY | stats NAME | merge NAME [full] | tokens NAME TEXT
  run NAME FILE K        FILE: id TAB query; one line for each: id TAB count TAB key:score,...
  time NAME FILE K       the same queries; prints the time of topk and count
The texts of files have the escapes of COPY: \\n, \\r, \\t and \\\\.";

/// The exit status of the program.
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = run(&args.iter().map(String::as_str).collect::<Vec<_>>());
    registry::stop();
    match result {
        Ok(true) => 0,
        Ok(false) => {
            eprintln!("{USAGE}");
            2
        }
        Err(why) => {
            eprintln!("sift_cli: {why}");
            1
        }
    }
}

/// False when the arguments are no command.
fn run(args: &[&str]) -> Result<bool, SiftError> {
    let &[base, command, name, ref rest @ ..] = args else {
        return Ok(false);
    };
    let temporary = std::env::var("SIFT_TMP").unwrap_or_else(|_| "/tmp".to_owned());
    registry::use_dirs(base, &temporary)?;
    if command == "create" {
        registry::create(name, rest.first().unwrap_or(&"dpp=256").to_string())?;
        return Ok(true);
    }
    let index = registry::open(name)?;
    match (command, rest) {
        ("load", [file]) => feed(&index, file, false)?,
        ("feed", [file]) => feed(&index, file, true)?,
        ("topk", [k, text]) => {
            let hits = query(&index, text.as_bytes()).best(number(k)?)?;
            hits.iter().for_each(|hit| println!("{}\t{:.6}", hit.key, hit.score));
        }
        ("count", [text]) => println!("{}", query(&index, text.as_bytes()).count()?),
        ("matches", [text]) => {
            query(&index, text.as_bytes()).keys()?.iter().for_each(|key| println!("{key}"));
        }
        ("stats", []) => stats(&index)?,
        ("merge", []) => merge::merge(&index, false)?,
        ("merge", [_]) => merge::merge(&index, true)?,
        ("tokens", [text]) => {
            println!("{}", String::from_utf8_lossy(&index.engine.tokens(text.as_bytes())?.join(&b' ')));
        }
        ("run", [file, k]) => answer(&index, file, number(k)?)?,
        ("time", [file, k]) => time(&index, file, number(k)?)?,
        _ => return Ok(false),
    }
    Ok(true)
}

const fn query<'a>(index: &'a Index, text: &'a [u8]) -> Query<'a> {
    Query { index, text, filter: None, table: None }
}

fn number<T: core::str::FromStr>(text: &str) -> Result<T, SiftError> {
    text.trim().parse().map_err(|_| SiftError::invalid(format!("\"{text}\" is not a number")))
}

/// Shows each line of a file as its first `fields` fields and the text after them.
fn lines(
    path: &str,
    fields: usize,
    mut each: impl FnMut(&[&str], &[u8]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let file = File::open(path).map_err(files::failed("open", path))?;
    for line in BufReader::new(file).split(b'\n') {
        let line = line.map_err(files::failed("read", path))?;
        let mut parts = line.splitn(fields + 1, |&b| b == b'\t');
        let head: Vec<_> = parts.by_ref().take(fields).map(|field| core::str::from_utf8(field).unwrap_or("")).collect();
        each(&head, &unescaped(parts.next().unwrap_or_default()))?;
    }
    Ok(())
}

fn unescaped(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.iter().copied();
    while let Some(byte) = bytes.next() {
        out.push(match byte {
            b'\\' => match bytes.next() {
                Some(b'n') => b'\n',
                Some(b'r') => b'\r',
                Some(b't') => b'\t',
                Some(other) => other,
                None => byte,
            },
            _ => byte,
        });
    }
    out
}

fn feed(index: &std::sync::Arc<Index>, path: &str, events: bool) -> Result<(), SiftError> {
    let mut feed = Feed::drain(index)?;
    let mut last = 0;
    lines(path, if events { 3 } else { 1 }, |head, text| {
        last = number(head[0])?;
        let (op, key) = match head {
            [_, op, key] => (op.bytes().next().unwrap_or(0), number(key)?),
            _ => (b'I', last),
        };
        feed.queued(last, op, key, (op != b'D').then_some(text))
    })?;
    println!("fed {} rows, up to {last}", feed.finish()?);
    Ok(())
}

fn answer(index: &Index, path: &str, k: usize) -> Result<(), SiftError> {
    lines(path, 1, |id, text| {
        let id = id[0];
        match query(index, text).best(k) {
            Err(why) => println!("{id}\terror\t{why}"),
            Ok(hits) => println!("{id}\t{}\t{}", query(index, text).count()?, shown(&hits)),
        }
        Ok(())
    })
}

fn shown(hits: &[Hit]) -> String {
    let hits: Vec<_> = hits.iter().map(|hit| format!("{}:{}", hit.key, score_text(hit.score.into()))).collect();
    hits.join(",")
}

fn time(index: &Index, path: &str, k: usize) -> Result<(), SiftError> {
    let (mut best, mut count) = (Vec::new(), Vec::new());
    lines(path, 1, |_, text| {
        let start = Instant::now();
        if query(index, text).best(k).is_ok() {
            best.push(start.elapsed().as_secs_f64() * 1e6);
            let start = Instant::now();
            query(index, text).count()?;
            count.push(start.elapsed().as_secs_f64() * 1e6);
        }
        Ok(())
    })?;
    println!("queries {}  topk {}  count {}", best.len(), summary(&mut best), summary(&mut count));
    Ok(())
}

fn summary(times: &mut [f64]) -> String {
    if times.is_empty() {
        return "none".to_owned();
    }
    times.sort_unstable_by(f64::total_cmp);
    let at = |percent: usize| times[(times.len() * percent / 100).min(times.len() - 1)];
    let mean = times.iter().sum::<f64>() / times.len() as f64;
    format!("median {:.1} us mean {mean:.1} us p95 {:.1} us", at(50), at(95))
}

fn stats(index: &Index) -> Result<(), SiftError> {
    let state = index.read()?;
    let (docs, dead) = (state.documents.len(), state.documents.dead().len());
    println!(
        "segments {} docs {docs} dead {dead} live {} drained {} bytes {} dpp {}",
        state.segments.len(),
        docs - dead,
        state.manifest.drained,
        state.bytes(),
        state.manifest.docs_per_page
    );
    Ok(())
}
