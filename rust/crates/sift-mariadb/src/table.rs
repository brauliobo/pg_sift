//! What an index asks its table and its queue, as statements of the server.
use sift_host::SiftError;

use crate::definition::Rows;
use crate::documents::{Change, Key};
use crate::server::{Connection, Row};

/// A statement that waits for a lock of a pending DDL would deadlock with the statement that called us.
const PREFIX: &str = "SET STATEMENT lock_wait_timeout=5 FOR";
/// Keys in one IN list: a long one takes longer to plan than to run, and may exceed `max_allowed_packet`.
const KEYS: usize = 2048;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct QueueRow {
    pub seq: i64,
    pub key: Key,
    pub change: Change,
}

/// How many rows wait in the queue and the highest number among them.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Waiting {
    pub rows: usize,
    pub last: i64,
}

/// The rows behind an index. Barriers of the queue are never among them.
pub trait Table {
    fn waiting(&mut self, after: i64) -> Result<Waiting, SiftError>;
    fn queue(&mut self, after: i64) -> Result<Vec<QueueRow>, SiftError>;
    /// The text of each row, in the order of `keys`; `None` for a row that is gone or has none.
    fn texts(&mut self, keys: &[Key]) -> Result<Vec<Option<Vec<u8>>>, SiftError>;
    fn exist(&mut self, keys: &[Key]) -> Result<Vec<bool>, SiftError>;
}

/// The table and the queue of one call, over one connection that its first statement opens.
#[derive(Debug)]
pub struct Sql<'a> {
    rows: &'a Rows,
    connection: Option<Connection>,
}

impl<'a> Sql<'a> {
    pub const fn new(rows: &'a Rows) -> Self {
        Self { rows, connection: None }
    }

    fn run(&mut self, query: &str, each: impl FnMut(&Row<'_>) -> Result<(), SiftError>) -> Result<(), SiftError> {
        let connection = match &mut self.connection {
            Some(open) => open,
            none => none.insert(Connection::open()?),
        };
        connection.rows(&format!("{PREFIX} {query}"), each)
    }

    /// Runs `select ... IN (keys)` and shows each row with the position of its key.
    fn look_up(&mut self, select: &str, keys: &[Key], mut each: impl FnMut(usize, &Row<'_>)) -> Result<(), SiftError> {
        let mut places: Vec<_> = keys.iter().copied().zip(0..).collect();
        places.sort_unstable();
        for some in keys.chunks(KEYS) {
            let list = some.iter().map(Key::to_string).collect::<Vec<_>>().join(",");
            self.run(&format!("{select} FROM {} WHERE {} IN ({list})", self.rows.source, self.rows.key), |row| {
                let key = row.integer::<Key>(0);
                let place = key.and_then(|key| places.binary_search_by_key(&key, |&(key, _)| key).ok());
                if let Some(place) = place {
                    each(places[place].1, row);
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}

impl Table for Sql<'_> {
    fn waiting(&mut self, after: i64) -> Result<Waiting, SiftError> {
        let query = format!(
            "SELECT COUNT(*), COALESCE(MAX(seq), 0) FROM {} WHERE seq > {after} AND op <> 'B'",
            self.rows.queue
        );
        let mut found = None;
        self.run(&query, |row| {
            found = row.integer(0).zip(row.integer(1)).map(|(rows, last)| Waiting { rows, last });
            Ok(())
        })?;
        found.ok_or_else(|| SiftError::invalid("sift: the queue did not answer"))
    }

    fn queue(&mut self, after: i64) -> Result<Vec<QueueRow>, SiftError> {
        let query =
            format!("SELECT seq, op, pk FROM {} WHERE seq > {after} AND op <> 'B' ORDER BY seq", self.rows.queue);
        let mut out = Vec::new();
        self.run(&query, |row| {
            let op = row.bytes(1).and_then(<[u8]>::first);
            let (Some(seq), Some(op), Some(key)) = (row.integer(0), op, row.integer(2)) else {
                return Err(SiftError::invalid("sift: the queue has a row without seq, op or key"));
            };
            out.push(QueueRow { seq, key, change: if *op == b'I' { Change::Insert } else { Change::Delete } });
            Ok(())
        })?;
        Ok(out)
    }

    fn texts(&mut self, keys: &[Key]) -> Result<Vec<Option<Vec<u8>>>, SiftError> {
        let mut texts = vec![None; keys.len()];
        let select = format!("SELECT {}, CONVERT({} USING utf8mb4)", self.rows.key, self.rows.text);
        self.look_up(&select, keys, |place, row| texts[place] = row.bytes(1).map(<[u8]>::to_vec))?;
        Ok(texts)
    }

    fn exist(&mut self, keys: &[Key]) -> Result<Vec<bool>, SiftError> {
        let mut exist = vec![false; keys.len()];
        self.look_up(&format!("SELECT {}", self.rows.key), keys, |place, _| exist[place] = true)?;
        Ok(exist)
    }
}
