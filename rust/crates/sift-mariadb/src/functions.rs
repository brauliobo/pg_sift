//! The SQL functions, one type for each. What a user sees of them is here: usage, limits, result texts.
use std::fmt::Write;
use std::sync::Arc;

use sift_host::SiftError;

use crate::documents::Key;
use crate::feed::Feed;
use crate::index::Index;
use crate::query::Query;
use crate::server::{Aggregate, Args, Function, Kind, Signature};
use crate::table::{Sql, Table};
use crate::{definition, merge, registry};

/// The most rows a top-k asks for: a result of that many hits is about 50 MB of JSON.
const MAX_HITS: i64 = 1_000_000;
/// The server cuts a stored result at the length it was told: this one makes room for any text.
const LONG_TEXT: u64 = 256 << 20;
const ID_SET_MAGIC: &[u8; 8] = b"SIFTIDS1";

/// `sift_version()`
#[derive(Debug)]
pub struct Version;

impl Function for Version {
    const SIGNATURE: Signature =
        Signature { usage: "sift_version()", kinds: &[], required: 0, nullable: true, max_length: Some(300) };
    type Value = Vec<u8>;

    fn call(_args: Args<'_>) -> Result<Option<Vec<u8>>, SiftError> {
        Ok(Some(crate::version().into_bytes()))
    }
}

const fn text(usage: &'static str, kinds: &'static [Kind], required: usize, max_length: u64) -> Signature {
    Signature { usage, kinds, required, nullable: true, max_length: Some(max_length) }
}

const fn integer(usage: &'static str, kinds: &'static [Kind], required: usize, nullable: bool) -> Signature {
    Signature { usage, kinds, required, nullable, max_length: None }
}

/// The first argument as the name of an index, which is also the name of a directory.
fn index_name<'a>(args: Args<'a>) -> Result<&'a str, SiftError> {
    let name = args.text(0).and_then(|name| core::str::from_utf8(name).ok());
    name.filter(|name| definition::is_index_name(name))
        .ok_or_else(|| SiftError::invalid("sift: an index name is 1 to 63 letters, digits or underscores"))
}

fn open(args: Args<'_>) -> Result<Arc<Index>, SiftError> {
    registry::open(index_name(args)?)
}

fn sql(index: &Index) -> Option<Sql<'_>> {
    index.definition.rows().map(Sql::new)
}

/// `sift_create(index, config)`
#[derive(Debug)]
pub struct Create;

impl Function for Create {
    const SIGNATURE: Signature = text("sift_create(index, config)", &[Kind::Text, Kind::Text], 2, 72);
    type Value = Vec<u8>;

    fn call(args: Args<'_>) -> Result<Option<Vec<u8>>, SiftError> {
        let name = index_name(args)?;
        let definition = args
            .text(1)
            .ok_or_else(|| SiftError::invalid("sift: an index needs a definition (the second argument)"))?;
        let definition = String::from_utf8(definition.to_vec())
            .map_err(|_| SiftError::invalid("sift: the definition of an index is not UTF-8"))?;
        registry::create(name, definition)?;
        // who defines an index over a database must be able to create its queue there, or the index would read tables of others
        let queue_answers =
            registry::open(name).and_then(|index| sql(&index).map_or(Ok(()), |mut table| table.waiting(0).map(|_| ())));
        if let Err(why) = queue_answers {
            registry::drop_index(name)?;
            return Err(why);
        }
        Ok(Some(format!("created {name}").into_bytes()))
    }
}

/// `sift_exists(index)`
#[derive(Debug)]
pub struct Exists;

impl Function for Exists {
    const SIGNATURE: Signature = integer("sift_exists(index)", &[Kind::Text], 1, false);
    type Value = i64;

    fn call(args: Args<'_>) -> Result<Option<i64>, SiftError> {
        registry::exists(index_name(args)?).map(|exists| Some(exists.into()))
    }
}

/// `sift_drop(index)`
#[derive(Debug)]
pub struct Drop;

impl Function for Drop {
    const SIGNATURE: Signature = text("sift_drop(index)", &[Kind::Text], 1, 72);
    type Value = Vec<u8>;

    fn call(args: Args<'_>) -> Result<Option<Vec<u8>>, SiftError> {
        let name = index_name(args)?;
        registry::drop_index(name)?;
        Ok(Some(format!("dropped {name}").into_bytes()))
    }
}

fn stats(index: &Index) -> Result<Vec<u8>, SiftError> {
    let state = index.read()?;
    let (docs, dead) = (state.documents.len(), state.documents.dead().len());
    let manifest = &state.manifest;
    // a queue that cannot be read, because its database is gone, is not what this call is about
    let pending =
        sql(index).and_then(|mut table| table.waiting(manifest.drained).ok()).map_or(0, |waiting| waiting.rows);
    let bytes = state.bytes();
    Ok(format!(
        "{{\"segments\":{},\"docs\":{docs},\"dead\":{dead},\"live\":{},\"drained\":{},\"pending\":{pending},\"bytes\":{bytes},\
         \"dpp\":{},\"docbase\":{},\"merges\":{},\"format\":{}}}",
        manifest.segments.len(),
        docs - dead,
        manifest.drained,
        manifest.docs_per_page,
        manifest.doc_base,
        state.merges,
        crate::manifest::FORMAT,
    )
    .into_bytes())
}

/// `sift_stats(index)`
#[derive(Debug)]
pub struct Stats;

impl Function for Stats {
    const SIGNATURE: Signature = text("sift_stats(index)", &[Kind::Text], 1, 512);
    type Value = Vec<u8>;

    fn call(args: Args<'_>) -> Result<Option<Vec<u8>>, SiftError> {
        stats(&*open(args)?).map(Some)
    }
}

/// `sift_watermark(index)`
#[derive(Debug)]
pub struct Watermark;

impl Function for Watermark {
    const SIGNATURE: Signature = integer("sift_watermark(index)", &[Kind::Text], 1, false);
    type Value = i64;

    fn call(args: Args<'_>) -> Result<Option<i64>, SiftError> {
        Ok(Some(open(args)?.read()?.manifest.drained))
    }
}

/// `sift_merge(index [, 'full'])`
#[derive(Debug)]
pub struct Merge;

impl Function for Merge {
    const SIGNATURE: Signature = text("sift_merge(index [, 'full'])", &[Kind::Text, Kind::Text], 1, 512);
    type Value = Vec<u8>;

    fn call(args: Args<'_>) -> Result<Option<Vec<u8>>, SiftError> {
        let index = open(args)?;
        merge::merge(&index, args.text(1).is_some_and(|how| how.starts_with(b"full")))?;
        stats(&index).map(Some)
    }
}

/// `sift_tokens(index, text)`
#[derive(Debug)]
pub struct Tokens;

impl Function for Tokens {
    const SIGNATURE: Signature = text("sift_tokens(index, text)", &[Kind::Text, Kind::Text], 2, LONG_TEXT);
    type Value = Vec<u8>;

    fn call(args: Args<'_>) -> Result<Option<Vec<u8>>, SiftError> {
        let Some(text) = args.text(1) else {
            return Ok(None);
        };
        let words = open(args)?.engine.tokens(text)?;
        Ok(Some(words.join(&b' ')))
    }
}

/// The filter of a query: a `sift_idset`, or a JSON array of keys. The keys ascend, each once.
fn filter(args: Args<'_>, i: usize) -> Result<Option<Vec<Key>>, SiftError> {
    let Some(given) = args.text(i) else {
        return Ok(None);
    };
    let mut keys = match given.strip_prefix(ID_SET_MAGIC).filter(|_| given.len() >= 16) {
        Some(set) => {
            let (count, keys) = set.split_at(8);
            if !keys.len().is_multiple_of(8) || count != (keys.len() as u64 / 8).to_le_bytes() {
                return Err(SiftError::invalid("sift: the filter is not a sift_idset"));
            }
            keys.chunks_exact(8).map(|key| sift_abi::bytes::u64_at(key, 0).cast_signed()).collect()
        }
        None => json_keys(given)
            .ok_or_else(|| SiftError::invalid("sift: the filter is a sift_idset or a JSON array of keys"))?,
    };
    keys.sort_unstable();
    keys.dedup();
    Ok(Some(keys))
}

/// The integers of the first `[...]` in the text.
fn json_keys(text: &[u8]) -> Option<Vec<Key>> {
    let list = &text[text.iter().position(|&b| b == b'[')? + 1..];
    let list = &list[..list.iter().position(|&b| b == b']').unwrap_or(list.len())];
    let numbers = list.split(|b| !b.is_ascii_digit() && *b != b'-');
    Some(numbers.filter_map(|number| core::str::from_utf8(number).ok()?.parse().ok()).collect())
}

fn query<T>(
    args: Args<'_>,
    filter_at: usize,
    run: impl FnOnce(Query<'_>) -> Result<T, SiftError>,
) -> Result<Option<T>, SiftError> {
    let Some(text) = args.text(1) else {
        return Ok(None);
    };
    let index = open(args)?;
    let filter = filter(args, filter_at)?;
    let mut table = sql(&index);
    let table = table.as_mut().map(|table| table as &mut dyn Table);
    run(Query { index: &index, text, filter: filter.as_deref(), table }).map(Some)
}

/// `sift_topk(index, query, k [, filter])`: `[{"id": key, "s": score}, ...]`, best first.
#[derive(Debug)]
pub struct TopK;

impl Function for TopK {
    const SIGNATURE: Signature = text(
        "sift_topk(index, query, k [, filter])",
        &[Kind::Text, Kind::Text, Kind::Integer, Kind::Text],
        3,
        LONG_TEXT,
    );
    type Value = Vec<u8>;

    fn call(args: Args<'_>) -> Result<Option<Vec<u8>>, SiftError> {
        let k = args.integer(2).unwrap_or(0);
        if args.text(1).is_none() || k < 1 {
            return Ok(None);
        }
        if k > MAX_HITS {
            return Err(SiftError::invalid("sift: sift_topk takes k from 1 to 1000000"));
        }
        let hits = query(args, 3, |query| query.best(k as usize))?;
        Ok(hits.map(|hits| hits_json(hits.iter().map(|hit| (hit.key, f64::from(hit.score))))))
    }
}

/// `sift_count(index, query [, filter])`
#[derive(Debug)]
pub struct Count;

impl Function for Count {
    const SIGNATURE: Signature =
        integer("sift_count(index, query [, filter])", &[Kind::Text, Kind::Text, Kind::Text], 2, true);
    type Value = i64;

    fn call(args: Args<'_>) -> Result<Option<i64>, SiftError> {
        query(args, 2, |query| query.count())
    }
}

/// `sift_matches(index, query [, filter])`: `[key, ...]`
#[derive(Debug)]
pub struct Matches;

impl Function for Matches {
    const SIGNATURE: Signature =
        text("sift_matches(index, query [, filter])", &[Kind::Text, Kind::Text, Kind::Text], 2, LONG_TEXT);
    type Value = Vec<u8>;

    fn call(args: Args<'_>) -> Result<Option<Vec<u8>>, SiftError> {
        Ok(query(args, 2, |query| query.keys())?.map(|keys| json_array(keys.into_iter())))
    }
}

/// `sift_ping(k)`: the JSON of a top-k of `k` made-up hits, to measure the call and `JSON_TABLE` without the engine.
#[derive(Debug)]
pub struct Ping;

impl Function for Ping {
    const SIGNATURE: Signature = Signature {
        usage: "sift_ping(k)",
        kinds: &[Kind::Integer],
        required: 1,
        nullable: true,
        max_length: Some(LONG_TEXT),
    };
    type Value = Vec<u8>;

    fn call(args: Args<'_>) -> Result<Option<Vec<u8>>, SiftError> {
        let Some(k) = args.integer(0) else {
            return Ok(None);
        };
        if !(0..=MAX_HITS).contains(&k) {
            return Err(SiftError::invalid("sift: sift_ping takes k from 0 to 1000000"));
        }
        Ok(Some(hits_json((0..k).map(|i| (1000 + i * 37, 20.0 - i as f64 * 0.37)))))
    }
}

fn hits_json(hits: impl Iterator<Item = (i64, f64)>) -> Vec<u8> {
    json_array(hits.map(|(id, score)| format!("{{\"id\":{id},\"s\":{}}}", score_text(score))))
}

fn json_array(items: impl Iterator<Item = impl core::fmt::Display>) -> Vec<u8> {
    let mut array = String::from("[");
    for item in items {
        let comma = if array.len() > 1 { "," } else { "" };
        // writing to a string never fails
        let _ = write!(array, "{comma}{item}");
    }
    array.push(']');
    array.into_bytes()
}

/// Nine significant digits, as `%.9g` of C: enough to give back the `f32` a score is.
pub fn score_text(score: f64) -> String {
    if score == 0.0 || !score.is_finite() {
        return score.to_string();
    }
    let scientific = format!("{score:.8e}");
    let (digits, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-4..9).contains(&exponent) {
        return trimmed(&format!("{score:.*}", (8 - exponent) as usize)).to_owned();
    }
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{}e{sign}{:02}", trimmed(digits), exponent.unsigned_abs())
}

fn trimmed(number: &str) -> &str {
    if number.contains('.') { number.trim_end_matches('0').trim_end_matches('.') } else { number }
}

/// `sift_idset(key)`: the keys of a group as a filter: the magic, their number and the keys, ascending, 8 bytes each.
#[derive(Debug, Default)]
pub struct IdSet(Vec<i64>);

impl Aggregate for IdSet {
    const SIGNATURE: Signature = Signature {
        usage: "sift_idset(key)",
        kinds: &[Kind::Integer],
        required: 1,
        nullable: false,
        max_length: Some(LONG_TEXT),
    };
    type Value = Vec<u8>;

    fn add(&mut self, args: Args<'_>) -> Result<(), SiftError> {
        self.0.extend(args.integer(0));
        Ok(())
    }

    fn finish(&mut self, _args: Args<'_>) -> Result<Vec<u8>, SiftError> {
        self.0.sort_unstable();
        self.0.dedup();
        let mut out = Vec::with_capacity(16 + self.0.len() * 8);
        out.extend_from_slice(ID_SET_MAGIC);
        out.extend_from_slice(&(self.0.len() as u64).to_le_bytes());
        self.0.iter().for_each(|id| out.extend_from_slice(&id.to_le_bytes()));
        Ok(out)
    }
}

/// What both aggregates that fill an index do. The first error is kept: the rows after it are skipped, and the call ends with it.
#[derive(Debug, Default)]
struct Filling {
    feed: Option<Feed>,
    failure: Option<SiftError>,
}

impl Filling {
    fn add(&mut self, row: impl FnOnce(&mut Option<Feed>) -> Result<(), SiftError>) {
        if self.failure.is_none()
            && let Err(why) = row(&mut self.feed)
        {
            self.failure = Some(why);
            self.feed = None;
        }
    }

    fn finish(&mut self) -> Result<i64, SiftError> {
        match self.failure.take() {
            Some(why) => Err(why),
            None => self.feed.take().map_or(Ok(0), Feed::finish),
        }
    }
}

/// The feed of a group, begun by its first row.
fn begun(feed: &mut Option<Feed>, begin: impl FnOnce() -> Result<Feed, SiftError>) -> Result<&mut Feed, SiftError> {
    match feed {
        Some(feed) => Ok(feed),
        none => Ok(none.insert(begin()?)),
    }
}

/// `sift_drain(index, seq, op, key, text)`: applies rows of the queue.
#[derive(Debug, Default)]
pub struct Drain(Filling);

impl Aggregate for Drain {
    const SIGNATURE: Signature = integer(
        "sift_drain(index, seq, op, key, text)",
        &[Kind::Text, Kind::Integer, Kind::Text, Kind::Integer, Kind::Text],
        5,
        false,
    );
    type Value = i64;

    fn add(&mut self, args: Args<'_>) -> Result<(), SiftError> {
        self.0.add(|feed| {
            let (Some(seq), Some(key)) = (args.integer(1), args.integer(3)) else {
                return Err(SiftError::invalid("sift: seq and the key of a row are never NULL"));
            };
            let op = args.text(2).map_or(b'D', |op| op.first().copied().unwrap_or(0));
            begun(feed, || Feed::drain(&open(args)?))?.queued(seq, op, key, args.text(4))
        });
        Ok(())
    }

    fn finish(&mut self, _args: Args<'_>) -> Result<i64, SiftError> {
        self.0.finish()
    }
}

/// `sift_load(index, watermark, key, text)`: replaces the documents of the index by the rows of the table.
#[derive(Debug, Default)]
pub struct Load(Filling);

impl Load {
    fn begin(args: Args<'_>) -> Result<Feed, SiftError> {
        let watermark =
            args.integer(1).ok_or_else(|| SiftError::invalid("sift: the watermark of a load is never NULL"))?;
        Feed::load(&open(args)?, watermark)
    }
}

impl Aggregate for Load {
    const SIGNATURE: Signature = integer(
        "sift_load(index, watermark, key, text)",
        &[Kind::Text, Kind::Integer, Kind::Integer, Kind::Text],
        4,
        false,
    );
    type Value = i64;

    fn add(&mut self, args: Args<'_>) -> Result<(), SiftError> {
        self.0.add(|feed| {
            let (Some(_), Some(key)) = (args.integer(1), args.integer(2)) else {
                return Err(SiftError::invalid("sift: the watermark and the key of a row are never NULL"));
            };
            begun(feed, || Self::begin(args))?.row(key, args.text(3))
        });
        Ok(())
    }

    /// An empty table has no row to begin with: its load empties the index.
    fn finish(&mut self, args: Args<'_>) -> Result<i64, SiftError> {
        self.0.add(|feed| begun(feed, || Self::begin(args)).map(|_| ()));
        self.0.finish()
    }
}
