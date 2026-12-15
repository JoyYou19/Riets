//! Loads a running core-runtime with inserts and checks, at the same time, that searches stay
//! correct while documents are inserted, upserted and deleted. Standard library only.
//!
//! ```text
//! cargo run --release --example write_check                    # load + checks
//! cargo run --release --example write_check -- --speed-only    # only the load, for docs/s
//! ```
//!
//! It creates its own database (`--database`, default `write_check`) and deletes it at the end.
//! It stops if that database already exists, so it never touches your data.
//!
//! Checked while the load runs:
//! * a document that is being upserted is always found, exactly once
//! * after an upsert is acknowledged, a search finds the new version and not the old one
//! * after a delete is acknowledged, a search no longer finds the document
//! * how long a single inserted document takes to become searchable (measured)
//!
//! Checked after the load: every 100th loaded document is found exactly once.
use std::{
    collections::HashMap,
    env,
    io::{self, BufRead, BufReader, Read, Write},
    net::TcpStream,
    process::ExitCode,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

type Failure = Box<dyn std::error::Error + Send + Sync>;

const VOCABULARY_SIZE: u64 = 60_000;
const WORDS_PER_DOCUMENT: usize = 70;
/// One loaded document in this many gets a word of its own, to look it up afterwards.
const MARKED_EVERY: u64 = 100;
const SEARCHABLE_LIMIT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

// ---------------------------------------------------------------- options

#[derive(Clone)]
struct Options {
    server: String,
    database: String,
    documents: u64,
    batch: u64,
    in_flight: usize,
    shards: u16,
    searchers: usize,
    watched: u64,
    minimum_seconds: u64,
    speed_only: bool,
    keep: bool,
}

const HELP: &str = "write_check [options]
  --server URL          default $CORELAMO_URL or http://localhost:6006
  --database NAME       created and deleted by this test, default write_check
  --documents N         documents to load, default 500000
  --batch N             documents per insert request, default 35000
  --in-flight N         insert requests at the same time, default 6
  --shards N            default 7
  --searchers N         threads searching the upserted documents, default 2
  --watched N           documents that are upserted over and over, default 20
  --minimum-seconds N   keep checking at least this long, default 10
  --speed-only          no checks, only the load
  --keep                do not delete the database at the end
Login: $CORELAMO_KEY, or $CORELAMO_USER / $CORELAMO_PASS (not needed with --auth false)";

fn parse_options() -> Result<Option<Options>, Failure> {
    let mut options = Options {
        server: env::var("CORELAMO_URL").unwrap_or_else(|_| "http://localhost:6006".to_owned()),
        database: "write_check".to_owned(),
        documents: 500_000,
        batch: 35_000,
        in_flight: 6,
        shards: 7,
        searchers: 2,
        watched: 20,
        minimum_seconds: 10,
        speed_only: false,
        keep: false,
    };
    let mut arguments = env::args().skip(1);
    while let Some(name) = arguments.next() {
        match name.as_str() {
            "--help" | "-h" => return Ok(None),
            "--speed-only" => options.speed_only = true,
            "--keep" => options.keep = true,
            _ => {
                let value = arguments
                    .next()
                    .ok_or_else(|| format!("{name}: unknown option or missing value"))?;
                match name.as_str() {
                    "--server" => options.server = value,
                    "--database" => options.database = value,
                    "--documents" => options.documents = value.parse()?,
                    "--batch" => options.batch = value.parse()?,
                    "--in-flight" => options.in_flight = value.parse()?,
                    "--shards" => options.shards = value.parse()?,
                    "--searchers" => options.searchers = value.parse()?,
                    "--watched" => options.watched = value.parse()?,
                    "--minimum-seconds" => options.minimum_seconds = value.parse()?,
                    _ => return Err(format!("unknown option {name}").into()),
                }
            }
        }
    }
    if options.batch == 0 || options.in_flight == 0 || options.watched == 0 {
        return Err("--batch, --in-flight and --watched must be at least 1".into());
    }
    Ok(Some(options))
}

// ---------------------------------------------------------------- JSON (reading replies)

#[derive(Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<Json>),
    Object(HashMap<String, Json>),
}

impl Json {
    fn get(&self, name: &str) -> Option<&Self> {
        match self {
            Self::Object(fields) => fields.get(name),
            _ => None,
        }
    }
    fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }
    fn as_number(&self) -> Option<f64> {
        match self {
            Self::Number(number) => Some(*number),
            _ => None,
        }
    }
}

struct JsonReader<'a> {
    text: &'a str,
    at: usize,
}

impl JsonReader<'_> {
    fn parse(text: &str) -> Result<Json, Failure> {
        let mut reader = JsonReader { text, at: 0 };
        let value = reader.value()?;
        if reader.peek().is_some() {
            return Err("text after the JSON value".into());
        }
        Ok(value)
    }

    /// The next byte that is not white space, without taking it.
    fn peek(&mut self) -> Option<u8> {
        while let Some(&byte) = self.text.as_bytes().get(self.at) {
            if !byte.is_ascii_whitespace() {
                return Some(byte);
            }
            self.at += 1;
        }
        None
    }

    fn take(&mut self, expected: u8) -> Result<(), Failure> {
        if self.peek() == Some(expected) {
            self.at += 1;
            return Ok(());
        }
        Err(format!(
            "invalid JSON: expected '{}' at byte {}",
            char::from(expected),
            self.at
        )
        .into())
    }

    fn value(&mut self) -> Result<Json, Failure> {
        match self.peek().ok_or("JSON ends too early")? {
            b'{' => {
                let mut fields = HashMap::new();
                self.take(b'{')?;
                while self.peek() != Some(b'}') {
                    if !fields.is_empty() {
                        self.take(b',')?;
                    }
                    let name = self.string()?;
                    self.take(b':')?;
                    fields.insert(name, self.value()?);
                }
                self.take(b'}')?;
                Ok(Json::Object(fields))
            }
            b'[' => {
                let mut items = Vec::new();
                self.take(b'[')?;
                while self.peek() != Some(b']') {
                    if !items.is_empty() {
                        self.take(b',')?;
                    }
                    items.push(self.value()?);
                }
                self.take(b']')?;
                Ok(Json::List(items))
            }
            b'"' => Ok(Json::Text(self.string()?)),
            _ => {
                let rest = &self.text[self.at..];
                let length = rest
                    .find(|character: char| ",]}".contains(character) || character.is_whitespace())
                    .unwrap_or(rest.len());
                let word = &rest[..length];
                self.at += length;
                match word {
                    "null" => Ok(Json::Null),
                    "true" => Ok(Json::Bool(true)),
                    "false" => Ok(Json::Bool(false)),
                    number => Ok(Json::Number(number.parse()?)),
                }
            }
        }
    }

    fn string(&mut self) -> Result<String, Failure> {
        self.take(b'"')?;
        let mut out = String::new();
        loop {
            let rest = &self.text[self.at..];
            let stop = rest.find(['"', '\\']).ok_or("JSON string not closed")?;
            out.push_str(&rest[..stop]);
            self.at += stop + 1;
            if rest.as_bytes()[stop] == b'"' {
                return Ok(out);
            }
            let escape = *rest
                .as_bytes()
                .get(stop + 1)
                .ok_or("JSON ends in an escape")?;
            self.at += 1;
            match escape {
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'b' => out.push('\u{8}'),
                b'f' => out.push('\u{c}'),
                b'u' => {
                    let digits = rest
                        .get(stop + 2..stop + 6)
                        .ok_or("JSON ends in an escape")?;
                    let code = u32::from_str_radix(digits, 16)?;
                    out.push(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER));
                    self.at += 4;
                }
                b'"' | b'\\' | b'/' => out.push(char::from(escape)),
                _ => return Err("unknown JSON escape".into()),
            }
        }
    }
}

fn json_quote(text: &str) -> String {
    let mut out = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            control if u32::from(control) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", u32::from(control)));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------- HTTP

/// One kept-open connection. Each thread has its own.
struct Client {
    address: String,
    key: Option<String>,
    connection: Option<BufReader<TcpStream>>,
}

impl Client {
    fn new(server: &str, key: Option<String>) -> Result<Self, Failure> {
        let address = server
            .strip_prefix("http://")
            .ok_or("only http:// server URLs are supported")?
            .trim_end_matches('/');
        let address = if address.contains(':') {
            address.to_owned()
        } else {
            format!("{address}:80")
        };
        Ok(Self {
            address,
            key,
            connection: None,
        })
    }

    /// Sends a request and returns (HTTP status, parsed body). Nothing is sent twice: a failed
    /// write could already have been applied.
    fn request(&mut self, method: &str, path: &str, body: &str) -> Result<(u16, Json), Failure> {
        // taken out, so a failed request leaves no half-read connection behind
        let mut connection = match self.connection.take() {
            Some(connection) => connection,
            None => {
                let stream = TcpStream::connect(&self.address)
                    .map_err(|error| format!("connecting to {}: {error}", self.address))?;
                stream.set_nodelay(true)?;
                stream.set_read_timeout(Some(REQUEST_TIMEOUT))?;
                stream.set_write_timeout(Some(REQUEST_TIMEOUT))?;
                BufReader::new(stream)
            }
        };
        let mut message = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n",
            self.address,
            body.len()
        );
        if let Some(key) = &self.key {
            message.push_str(&format!("X-Corelamo-Key: {key}\r\n"));
        }
        message.push_str("\r\n");
        message.push_str(body);
        connection.get_mut().write_all(message.as_bytes())?;

        let (status, reply, keep_open) = read_response(&mut connection)
            .map_err(|error| format!("{method} {path}: reading the reply: {error}"))?;
        if keep_open {
            self.connection = Some(connection);
        }
        let text = String::from_utf8(reply)?;
        let json = if text.trim().is_empty() {
            Json::Null
        } else {
            JsonReader::parse(&text).unwrap_or(Json::Text(text))
        };
        Ok((status, json))
    }

    /// Like `request`, but a status of 400 or more is an error.
    fn send(&mut self, method: &str, path: &str, body: &str) -> Result<Json, Failure> {
        let (status, reply) = self.request(method, path, body)?;
        if status >= 400 {
            let detail = reply
                .get("detail")
                .and_then(Json::as_text)
                .map_or_else(|| format!("{reply:?}"), str::to_owned);
            return Err(format!("{method} {path}: HTTP {status}: {detail}").into());
        }
        Ok(reply)
    }
}

fn read_response(connection: &mut BufReader<TcpStream>) -> io::Result<(u16, Vec<u8>, bool)> {
    let invalid = |message: &str| io::Error::new(io::ErrorKind::InvalidData, message.to_owned());
    let mut line = String::new();
    connection.read_line(&mut line)?;
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| invalid("no status line"))?;
    let mut length = None;
    let mut chunked = false;
    let mut keep_open = true;
    loop {
        line.clear();
        if connection.read_line(&mut line)? == 0 {
            return Err(invalid("connection closed inside the headers"));
        }
        let Some((name, value)) = line.trim_end().split_once(':') else {
            break;
        };
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.parse::<usize>().ok(),
            "transfer-encoding" => chunked = value.eq_ignore_ascii_case("chunked"),
            "connection" => keep_open = !value.eq_ignore_ascii_case("close"),
            _ => {}
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            line.clear();
            connection.read_line(&mut line)?;
            let size_text = line.split(';').next().unwrap_or_default().trim();
            let size =
                usize::from_str_radix(size_text, 16).map_err(|_| invalid("invalid chunk size"))?;
            let start = body.len();
            body.resize(start + size, 0);
            connection.read_exact(&mut body[start..])?;
            line.clear();
            connection.read_line(&mut line)?; // the line end after the chunk
            if size == 0 {
                break;
            }
        }
    } else if let Some(length) = length {
        body.resize(length, 0);
        connection.read_exact(&mut body)?;
    } else {
        connection.read_to_end(&mut body)?;
        keep_open = false;
    }
    Ok((status, body, keep_open))
}

// ---------------------------------------------------------------- documents

/// A number as a word of consonants: no analyzer splits it at a digit, and no stemmer or
/// stopword list changes it.
fn word(prefix: &str, number: u64) -> String {
    const LETTERS: [char; 10] = ['b', 'c', 'f', 'g', 'h', 'j', 'k', 'q', 'v', 'z'];
    let digits = number.to_string();
    let letters = digits
        .chars()
        .filter_map(|digit| digit.to_digit(10))
        .map(|digit| LETTERS[digit as usize]);
    prefix.chars().chain(letters).collect()
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    /// Low numbers come up far more often, like common words in real text.
    fn word_number(&mut self) -> u64 {
        let fraction = (self.next() >> 11) as f64 / (1u64 << 53) as f64;
        (fraction.powi(4) * VOCABULARY_SIZE as f64) as u64
    }
}

fn document(id: &str, version: u64, body: &str) -> String {
    format!("{{\"id\":\"{id}\",\"version\":{version},\"body\":\"{body}\"}}")
}

/// The body of one insert request: documents `first..end`, the same on every run.
fn load_batch(first: u64, end: u64, vocabulary: &[String]) -> String {
    let mut random = Random((first + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut request = String::from("[");
    for number in first..end {
        if number > first {
            request.push(',');
        }
        let mut body = String::with_capacity(WORDS_PER_DOCUMENT * 8);
        if number % MARKED_EVERY == 0 {
            body.push_str(&word("wm", number));
        }
        for _ in 0..WORDS_PER_DOCUMENT {
            body.push(' ');
            body.push_str(&vocabulary[random.word_number() as usize]);
        }
        request.push_str(&document(&format!("load-{number}"), 0, &body));
    }
    request.push(']');
    request
}

// ---------------------------------------------------------------- the checks

#[derive(Default)]
struct Results {
    inserted: AtomicU64,
    load_done: AtomicBool,
    stop: AtomicBool,
    searches: AtomicU64,
    upserts: AtomicU64,
    deletes: AtomicU64,
    /// missing once, found by the search right after it
    missing_for_a_moment: AtomicU64,
    failures: Mutex<HashMap<&'static str, (u64, String)>>,
    searchable_after: Mutex<Vec<Duration>>,
}

impl Results {
    /// Counts a failed check and keeps its first example.
    fn fail(&self, check: &'static str, example: String) {
        let mut failures = self.failures.lock().unwrap();
        let entry = failures.entry(check).or_insert((0, example));
        entry.0 += 1;
    }
}

struct Database {
    client: Client,
    path: String,
}

impl Database {
    fn new(options: &Options, key: &Option<String>) -> Result<Self, Failure> {
        Ok(Self {
            client: Client::new(&options.server, key.clone())?,
            path: format!("/api/databases/{}", options.database),
        })
    }

    /// Sends a batch and checks that the server reports `expected` documents done.
    fn write(
        &mut self,
        command: &str,
        done_field: &str,
        body: &str,
        expected: u64,
    ) -> Result<(), Failure> {
        let method = if command == "delete" {
            "DELETE"
        } else {
            "POST"
        };
        let path = format!("{}/{command}", self.path);
        let reply = self.client.send(method, &path, body)?;
        let done = reply
            .get("data")
            .and_then(|data| data.get(done_field))
            .and_then(Json::as_number);
        if done != Some(expected as f64) {
            let shown: String = format!("{reply:?}").chars().take(400).collect();
            return Err(format!("{command}: expected {expected} documents done: {shown}").into());
        }
        Ok(())
    }

    /// (id, version) of every hit for one word.
    fn search(&mut self, word: &str) -> Result<Vec<(String, u64)>, Failure> {
        let body = format!("{{\"query\":{{\"term\":\"{word}\"}},\"docs\":10}}");
        let reply = self
            .client
            .send("POST", &format!("{}/search", self.path), &body)?;
        let Some(Json::List(hits)) = reply.get("data") else {
            return Err(format!("search reply without a list of hits: {reply:?}").into());
        };
        hits.iter()
            .map(|hit| {
                let id = hit
                    .get("id")
                    .and_then(Json::as_text)
                    .ok_or("hit without id")?;
                let version = hit
                    .get("data")
                    .and_then(|data| data.get("version"))
                    .and_then(Json::as_number)
                    .ok_or("hit without version")?;
                Ok((id.to_owned(), version as u64))
            })
            .collect()
    }

    fn times_found(&mut self, word: &str, id: &str) -> Result<usize, Failure> {
        let hits = self.search(word)?;
        Ok(hits.iter().filter(|(hit_id, _)| hit_id == id).count())
    }
}

fn watched_id(number: u64) -> String {
    format!("watched-{number}")
}

fn watched_batch(options: &Options, version: u64) -> String {
    let documents: Vec<String> = (0..options.watched)
        .map(|number| {
            let body = format!(
                "{} {}",
                word("ww", number),
                word("wv", version * options.watched + number)
            );
            document(&watched_id(number), version, &body)
        })
        .collect();
    format!("[{}]", documents.join(","))
}

/// Inserts the batches this thread gets until none is left.
fn load(
    options: &Options,
    key: &Option<String>,
    next_batch: &AtomicU64,
    vocabulary: &[String],
    results: &Results,
) -> Result<(), Failure> {
    let mut database = Database::new(options, key)?;
    while !results.stop.load(Ordering::Relaxed) {
        let first = next_batch.fetch_add(1, Ordering::Relaxed) * options.batch;
        if first >= options.documents {
            break;
        }
        let end = (first + options.batch).min(options.documents);
        let body = load_batch(first, end, vocabulary);
        database.write("insert", "inserted", &body, end - first)?;
        results.inserted.fetch_add(end - first, Ordering::Relaxed);
    }
    Ok(())
}

/// Upserts the watched documents again and again, and after each acknowledgement looks for
/// the new and the old version.
fn upsert_and_check(
    options: &Options,
    key: &Option<String>,
    results: &Results,
) -> Result<(), Failure> {
    let mut database = Database::new(options, key)?;
    let mut version = 1;
    while !results.stop.load(Ordering::Relaxed) {
        let body = watched_batch(options, version);
        database.write("upsert", "upserted", &body, options.watched)?;
        results
            .upserts
            .fetch_add(options.watched, Ordering::Relaxed);
        // not all of them: the next upsert should follow while the server is still busy
        for number in (0..options.watched).skip((version % 4) as usize).step_by(4) {
            let id = watched_id(number);
            let new_word = word("wv", version * options.watched + number);
            let old_word = word("wv", (version - 1) * options.watched + number);
            let hits = database.search(&new_word)?;
            match hits.iter().find(|(hit_id, _)| *hit_id == id) {
                None => results.fail(
                    "acknowledged upsert not searchable",
                    format!("{id} version {version}"),
                ),
                Some((_, found)) if *found != version => results.fail(
                    "acknowledged upsert returns old content",
                    format!("{id}: expected version {version}, got {found}"),
                ),
                Some(_) => {}
            }
            if database.times_found(&old_word, &id)? > 0 {
                results.fail(
                    "old version still searchable after an upsert",
                    format!("{id} version {}", version - 1),
                );
            }
        }
        version += 1;
    }
    Ok(())
}

/// Searches the documents that are being upserted: each has to be there, once, at all times.
fn search_watched(
    options: &Options,
    key: &Option<String>,
    results: &Results,
    searcher: u64,
) -> Result<(), Failure> {
    let mut database = Database::new(options, key)?;
    let mut random = Random(searcher + 99);
    while !results.stop.load(Ordering::Relaxed) {
        let number = random.next() % options.watched;
        let (watched_word, id) = (word("ww", number), watched_id(number));
        let mut found = database.times_found(&watched_word, &id)?;
        results.searches.fetch_add(1, Ordering::Relaxed);
        if found == 0 {
            found = database.times_found(&watched_word, &id)?;
            if found == 0 {
                results.fail(
                    "document missing during upserts (twice in a row)",
                    id.clone(),
                );
            } else {
                results.missing_for_a_moment.fetch_add(1, Ordering::Relaxed);
            }
        }
        if found > 1 {
            results.fail(
                "document found more than once during upserts",
                format!("{id}: {found} hits"),
            );
        }
    }
    Ok(())
}

/// Inserts one document, measures when it becomes searchable, deletes it, checks it is gone.
fn insert_and_delete(
    options: &Options,
    key: &Option<String>,
    results: &Results,
) -> Result<(), Failure> {
    let mut database = Database::new(options, key)?;
    let mut number = 0;
    while !results.stop.load(Ordering::Relaxed) {
        let id = format!("single-{number}");
        let single_word = word("ws", number);
        let body = format!("[{}]", document(&id, 0, &single_word));
        database.write("insert", "inserted", &body, 1)?;
        let acknowledged = Instant::now();
        while database.times_found(&single_word, &id)? == 0 {
            if acknowledged.elapsed() > SEARCHABLE_LIMIT {
                results.fail("inserted document never became searchable", id.clone());
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        results
            .searchable_after
            .lock()
            .unwrap()
            .push(acknowledged.elapsed());

        database.write("delete", "deleted", &format!("[\"{id}\"]"), 1)?;
        results.deletes.fetch_add(1, Ordering::Relaxed);
        if database.times_found(&single_word, &id)? > 0 {
            results.fail("deleted document still searchable", id);
        }
        number += 1;
    }
    Ok(())
}

/// Every marked document of the load has to be found once.
fn check_loaded(
    options: &Options,
    key: &Option<String>,
    results: &Results,
) -> Result<u64, Failure> {
    let mut database = Database::new(options, key)?;
    let mut checked = 0;
    for number in (0..options.documents).step_by(MARKED_EVERY as usize) {
        let (marked_word, id) = (word("wm", number), format!("load-{number}"));
        let started = Instant::now();
        let found = loop {
            let found = database.times_found(&marked_word, &id)?;
            // the last batches may still be on their way into the index
            if found > 0 || started.elapsed() > SEARCHABLE_LIMIT {
                break found;
            }
            thread::sleep(Duration::from_millis(5));
        };
        if found != 1 {
            results.fail(
                "loaded document not found once",
                format!("{id}: {found} hits"),
            );
            if found == 0 {
                break; // each further one would wait for the full limit
            }
        }
        checked += 1;
    }
    Ok(checked)
}

// ---------------------------------------------------------------- the run

fn log_in(options: &Options) -> Result<Option<String>, Failure> {
    if let Ok(key) = env::var("CORELAMO_KEY") {
        return Ok(Some(key));
    }
    let mut client = Client::new(&options.server, None)?;
    let (status, _) = client.request("GET", "/api/list-databases", "")?;
    if status != 401 {
        return Ok(None); // started with --auth false
    }
    let user = env::var("CORELAMO_USER").unwrap_or_else(|_| "admin".to_owned());
    let password = env::var("CORELAMO_PASS").unwrap_or_else(|_| "secret".to_owned());
    let body = format!(
        "{{\"username\":{},\"password\":{}}}",
        json_quote(&user),
        json_quote(&password)
    );
    let reply = client.send("POST", "/api/login", &body)?;
    let token = reply
        .get("data")
        .and_then(|data| data.get("token"))
        .and_then(Json::as_text)
        .ok_or("login reply without a token")?;
    Ok(Some(token.to_owned()))
}

fn prepare(options: &Options, key: &Option<String>) -> Result<(), Failure> {
    let mut database = Database::new(options, key)?;
    let path = database.path.clone();
    let shards = format!("{{\"shard_count\":{}}}", options.shards);
    database
        .client
        .send("POST", &format!("{path}/create-database"), &shards)
        .map_err(|error| {
            format!(
                "{error}\nThis test only uses a new database; pick another name with --database"
            )
        })?;
    Ok(())
}

fn run(options: &Options, key: &Option<String>, results: &Results) -> Result<(), Failure> {
    let mut database = Database::new(options, key)?;
    let path = database.path.clone();
    // fails when the new database is already running, which is fine
    database
        .client
        .request("POST", &format!("{path}/start-database"), "")?;
    let policy = r#"{"analyzers":{"$default":{"stemming":null}},
        "document":{"id":"id","version":"integer","body":"text"}}"#;
    database
        .client
        .send("POST", &format!("{path}/set-policy"), policy)?;

    let vocabulary: Vec<String> = (0..VOCABULARY_SIZE)
        .map(|number| word("x", number))
        .collect(); // "x": never a checked word
    if !options.speed_only {
        // version 0 has to be searchable before anything looks for it
        database.write(
            "upsert",
            "upserted",
            &watched_batch(options, 0),
            options.watched,
        )?;
    }

    let next_batch = AtomicU64::new(0);
    let errors: Mutex<Vec<String>> = Mutex::new(Vec::new());
    // a thread that cannot go on ends the whole run
    let watch = |outcome: Result<(), Failure>| {
        if let Err(error) = outcome {
            errors.lock().unwrap().push(error.to_string());
            results.stop.store(true, Ordering::Relaxed);
        }
    };
    let started = Instant::now();
    let mut load_seconds = 0.0;
    thread::scope(|scope| {
        let loaders: Vec<_> = (0..options.in_flight)
            .map(|_| scope.spawn(|| watch(load(options, key, &next_batch, &vocabulary, results))))
            .collect();
        if !options.speed_only {
            scope.spawn(|| watch(upsert_and_check(options, key, results)));
            scope.spawn(|| watch(insert_and_delete(options, key, results)));
            for searcher in 0..options.searchers as u64 {
                let watch = &watch;
                scope.spawn(move || watch(search_watched(options, key, results, searcher)));
            }
        }
        scope.spawn(|| {
            let mut before = 0;
            while !results.load_done.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_secs(1));
                let inserted = results.inserted.load(Ordering::Relaxed);
                println!(
                    "{:>5.0} s  {inserted:>9} inserted  {:>7} docs in this second",
                    started.elapsed().as_secs_f64(),
                    inserted - before
                );
                before = inserted;
            }
        });
        for loader in loaders {
            drop(loader.join());
        }
        load_seconds = started.elapsed().as_secs_f64();
        results.load_done.store(true, Ordering::Relaxed);
        while !options.speed_only
            && !results.stop.load(Ordering::Relaxed)
            && started.elapsed().as_secs() < options.minimum_seconds
        {
            thread::sleep(Duration::from_millis(50));
        }
        results.stop.store(true, Ordering::Relaxed);
    });
    let errors = errors.into_inner()?;
    if !errors.is_empty() {
        return Err(errors.join("\n").into());
    }

    let inserted = results.inserted.load(Ordering::Relaxed);
    println!(
        "\nload: {inserted} documents in {load_seconds:.2} s = {:.0} docs/s",
        inserted as f64 / load_seconds
    );
    if options.speed_only {
        return Ok(());
    }
    let checked = check_loaded(options, key, results)?;
    println!(
        "checked: {} upserts, {} searches during them, {} deletes, {checked} loaded documents",
        results.upserts.load(Ordering::Relaxed),
        results.searches.load(Ordering::Relaxed),
        results.deletes.load(Ordering::Relaxed),
    );
    let mut delays = results.searchable_after.lock().unwrap();
    delays.sort_unstable();
    if let (Some(median), Some(slowest)) = (delays.get(delays.len() / 2), delays.last()) {
        println!(
            "single insert searchable after acknowledgement: median {median:.1?}, slowest {slowest:.1?}"
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    let options = match parse_options() {
        Ok(Some(options)) => options,
        Ok(None) => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("{error}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    let results = Results::default();
    let key = match log_in(&options).and_then(|key| prepare(&options, &key).map(|()| key)) {
        Ok(key) => key,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    let outcome = run(&options, &key, &results);

    // the database is ours from here on: `prepare` fails when it already existed
    if !options.keep {
        let deleted = Database::new(&options, &key).and_then(|mut database| {
            let path = format!("{}/delete-database", database.path);
            database.client.send("DELETE", &path, "")
        });
        if let Err(error) = deleted {
            eprintln!("could not delete '{}': {error}", options.database);
        }
    }

    let momentary = results.missing_for_a_moment.load(Ordering::Relaxed);
    if momentary > 0 {
        println!(
            "WARNING  {momentary} searches missed an upserted document that the next search found"
        );
    }
    let failures = results.failures.lock().unwrap();
    for (check, (count, example)) in failures.iter() {
        println!("FAILED   {check}: {count} times, first: {example}");
    }
    if let Err(error) = outcome {
        eprintln!("STOPPED  {error}");
        return ExitCode::from(2);
    }
    if !failures.is_empty() {
        return ExitCode::FAILURE;
    }
    if !options.speed_only {
        println!("all checks passed");
    }
    ExitCode::SUCCESS
}
