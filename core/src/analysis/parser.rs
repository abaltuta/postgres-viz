use serde::de::DeserializeOwned;
use serde_json::Value;
use std::ffi::{CStr, CString, c_char, c_void};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::Duration;
#[path = "modern.rs"]
mod modern;

// pg_query's safe SQL entry point serializes to protobuf. The underlying
// library also exports its original, sparse JSON AST used by the Go resolver.
#[repr(C)]
struct RawResult {
    tree: *mut c_char,
    stderr: *mut c_char,
    error: *mut c_void,
}
#[repr(C)]
struct RawPlResult {
    functions: *mut c_char,
    error: *mut c_void,
}
unsafe extern "C" {
    fn pg_query_parse(sql: *const c_char) -> RawResult;
    fn pg_query_free_parse_result(result: RawResult);
    fn pg_query_parse_plpgsql(sql: *const c_char) -> RawPlResult;
    fn pg_query_free_plpgsql_parse_result(result: RawPlResult);
}

fn parse_pl(sql: &str) -> pg_query::Result<Value> {
    let err = match pg_query::parse_plpgsql(sql) {
        Err(err @ pg_query::Error::InvalidJson(_)) => err,
        result => return result,
    };
    // libpg_query 18.6 emits an extra '}' for each unsupported trigger
    // datum. Keep the empty slots so later datum numbers still resolve.
    let input = CString::new(sql)?;
    // The safe wrapper discards the original bytes on a decoding error.
    let raw = unsafe {
        let result = pg_query_parse_plpgsql(input.as_ptr());
        let raw = if result.error.is_null() && !result.functions.is_null() {
            Some(
                CStr::from_ptr(result.functions)
                    .to_string_lossy()
                    .into_owned(),
            )
        } else {
            None
        };
        pg_query_free_plpgsql_parse_result(result);
        raw
    };
    let Some(mut raw) = raw else { return Err(err) };
    // Restrict repairs to the run immediately following OLD, never SQL text.
    let old = r#"{"PLpgSQL_rec":{"refname":"old","dno":1}}"#;
    let Some(start) = raw.find(old).map(|i| i + old.len()) else {
        return Err(err);
    };
    let mut end = start;
    while raw[end..].starts_with(",{}}") {
        end += 4;
    }
    raw.replace_range(start..end, &",{}".repeat((end - start) / 4));
    serde_json::from_str(&raw).map_err(|_| err)
}

fn with_sql_json<T>(sql: &str, map: impl FnOnce(&[u8]) -> Option<T>) -> Option<T> {
    let c = CString::new(sql).ok()?;
    // Both functions use the exact pg_query.h struct from the pinned crate.
    // The bytes belong to result until the matching free call below.
    unsafe {
        let result = pg_query_parse(c.as_ptr());
        let tree = if result.error.is_null() && !result.tree.is_null() {
            map(CStr::from_ptr(result.tree).to_bytes())
        } else {
            None
        };
        pg_query_free_parse_result(result);
        tree
    }
}

fn sql_json(sql: &str) -> Option<Value> {
    with_sql_json(sql, |tree| serde_json::from_slice(tree).ok())
}

fn write_sql(output: &mut impl Write, sql: &str, version: i32) -> io::Result<()> {
    let response = with_sql_json(sql, |tree| {
        // The parent decodes these lines with Serde's default recursion limit.
        // Handle deep trees here so they do not interrupt the worker protocol.
        let mut depth = 0;
        let mut in_string = false;
        let mut returning = false;
        let mut bytes = tree.iter();
        while let Some(&byte) = bytes.next() {
            match byte {
                b'\n' => return None,
                b'\\' if in_string => {
                    bytes.next();
                }
                b'"' => {
                    returning |= !in_string && bytes.as_slice().starts_with(b"returningClause\":");
                    in_string = !in_string;
                }
                b'{' | b'[' if !in_string => {
                    depth += 1;
                    if depth == 128 {
                        return None;
                    }
                }
                b'}' | b']' if !in_string => depth -= 1,
                _ => {}
            }
        }
        if returning {
            let normalized = modern::normalize(serde_json::from_slice(tree).ok()?, version);
            return Some(serde_json::to_writer(&mut *output, &normalized).map_err(Into::into));
        }
        Some(output.write_all(tree))
    });
    match response {
        Some(result) => result,
        None => Ok(serde_json::to_writer(output, &modern::sql(sql, version))?),
    }
}

pub fn worker() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = BufWriter::new(io::stdout().lock());
    let mut line = String::new();
    while input.read_line(&mut line)? != 0 {
        let (mode, sql): (Value, String) = serde_json::from_str(&line)?;
        match request_mode(&mode) {
            Some((mode, version)) if *mode == "sql_scan" => {
                // Frame the tree separately so its recursion limit is unchanged.
                write_sql(&mut output, &sql, version)?;
                output.write_all(b"\n")?;
                output.flush()?;
                serde_json::to_writer(&mut output, &scan_tokens(&sql))?;
            }
            Some((mode, _)) if *mode == "scan" => {
                serde_json::to_writer(&mut output, &scan_tokens(&sql))?;
            }
            Some((mode, version)) if *mode == false => write_sql(&mut output, &sql, version)?,
            Some((mode, version)) => {
                serde_json::to_writer(&mut output, &parse_request(mode, &sql, version))?;
            }
            None => output.write_all(b"null")?,
        }
        output.write_all(b"\n")?;
        output.flush()?;
        line.clear();
    }
    Ok(())
}

fn request_mode(mode: &Value) -> Option<(&Value, i32)> {
    if let Some(spec) = mode.as_array() {
        Some((spec.first()?, spec.get(1)?.as_i64()? as i32))
    } else {
        Some((mode, 0))
    }
}

fn scan_tokens(sql: &str) -> Option<Vec<[usize; 2]>> {
    let scan = pg_query::scan(sql).ok()?;
    scan.tokens
        .iter()
        .filter(|t| {
            !matches!(
                t.token(),
                pg_query::protobuf::Token::SqlComment | pg_query::protobuf::Token::CComment
            )
        })
        .map(|t| Some([t.start.try_into().ok()?, t.end.try_into().ok()?]))
        .collect()
}

fn parse_request(mode: &Value, sql: &str, version: i32) -> Option<Value> {
    let parse_sql = || match sql_json(sql) {
        Some(tree) => modern::normalize(tree, version),
        None => modern::sql(sql, version),
    };
    let parse_pl = || {
        parse_pl(sql).or_else(|err| match err {
            pg_query::Error::Parse(ref message) => {
                modern::pl(sql, version, message).unwrap_or(Err(err))
            }
            _ => Err(err),
        })
    };
    if *mode == true {
        parse_pl().ok()
    } else if *mode == "sql_rejected" {
        match pg_query::parse(sql, 0) {
            Ok(_) => Some(false.into()),
            Err(pg_query::Error::Parse(_)) => Some(modern::sql(sql, version).is_none().into()),
            Err(_) => None,
        }
    } else if *mode == "pl_result" {
        Some(match parse_pl() {
            Ok(tree) => serde_json::json!({"tree":tree}),
            Err(pg_query::Error::Parse(error)) => serde_json::json!({"error":error}),
            Err(_) => return None,
        })
    } else {
        parse_sql()
    }
}

#[derive(Clone, Copy)]
enum Request {
    Sql,
    Scan,
    SqlScan,
    SqlRejected,
    PlResult,
}

impl Request {
    fn mode(self) -> Value {
        match self {
            Self::Sql => false.into(),
            Self::Scan => "scan".into(),
            Self::SqlScan => "sql_scan".into(),
            Self::SqlRejected => "sql_rejected".into(),
            Self::PlResult => "pl_result".into(),
        }
    }

    fn read(self, input: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<Response> {
        Ok(match self {
            Self::Scan => Response::Scan(read_reply(input, line)?),
            _ => Response::Json(read_reply(input, line)?),
        })
    }
}

enum Response {
    Json(Option<Value>),
    Scan(Option<Vec<[usize; 2]>>),
}

#[test]
fn combined_sql_reply_is_available_before_the_scan_reply() {
    let mut input = &b"{\"stmts\":[]}\n"[..];
    let reply = Request::SqlScan.read(&mut input, &mut Vec::new());
    assert!(matches!(reply, Ok(Response::Json(Some(tree))) if tree["stmts"].is_array()));
}

fn read_reply<T: DeserializeOwned>(input: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<T> {
    line.clear();
    input.read_until(b'\n', line)?;
    if line.last() != Some(&b'\n') {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(serde_json::from_slice(line)?)
}

struct Worker {
    child: Child,
    request: SyncSender<(Request, i32, String)>,
    response: Receiver<Response>,
    thread: Option<JoinHandle<()>>,
    count: usize,
}

#[test]
fn worker_uses_the_configured_executable() {
    let missing = tempfile::tempdir().unwrap().path().join("missing-worker");
    assert!(Worker::start(&missing).is_none());
}

impl Worker {
    fn start(executable: &std::path::Path) -> Option<Self> {
        let mut child = Command::new(executable)
            .arg("__native-parser")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        let mut input = BufWriter::new(child.stdin.take()?);
        let mut output = BufReader::new(child.stdout.take()?);
        let (request, requests) = mpsc::sync_channel::<(Request, i32, String)>(1);
        let (replies, response) = mpsc::channel();
        let thread = thread::spawn(move || {
            let mut line = Vec::new();
            for (request, version, sql) in requests {
                if serde_json::to_writer(&mut input, &((request.mode(), version), sql)).is_err()
                    || input.write_all(b"\n").is_err()
                    || input.flush().is_err()
                {
                    break;
                }
                let Ok(response) = request.read(&mut output, &mut line) else {
                    break;
                };
                if replies.send(response).is_err() {
                    break;
                }
                if matches!(request, Request::SqlScan) {
                    let Ok(spans) = read_reply(&mut output, &mut line) else {
                        break;
                    };
                    if replies.send(Response::Scan(spans)).is_err() {
                        break;
                    }
                }
            }
        });
        Some(Self {
            child,
            request,
            response,
            thread: Some(thread),
            count: 0,
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Wake a reader thread parked between requests before joining it.
        let (closed, _) = mpsc::sync_channel(0);
        drop(std::mem::replace(&mut self.request, closed));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
pub(crate) struct Parser {
    executable: std::path::PathBuf,
    worker: Option<Worker>,
    version: i32,
    #[cfg(test)]
    pub(super) scans: usize,
}

impl Parser {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::default()
    }
    #[cfg(test)]
    pub(crate) fn for_version(version: i32) -> Self {
        Self::with_worker(version, std::path::Path::new(""))
    }
    pub(crate) fn with_worker(version: i32, executable: &std::path::Path) -> Self {
        Self {
            executable: executable.to_owned(),
            version,
            ..Self::default()
        }
    }
    fn start_request(&mut self, request: Request, sql: &str) -> Option<()> {
        let operations = if matches!(request, Request::SqlScan) {
            2
        } else {
            1
        };
        if self
            .worker
            .as_ref()
            .is_none_or(|w| w.count + operations > 500)
        {
            self.worker = Worker::start(&self.executable);
        }
        let worker = self.worker.as_mut()?;
        worker.count += operations;
        if worker
            .request
            .send((request, self.version, sql.to_owned()))
            .is_ok()
        {
            return Some(());
        }
        self.worker = None;
        None
    }

    fn receive(&mut self) -> Option<Response> {
        let worker = self.worker.as_ref()?;
        if let Ok(result) = worker.response.recv_timeout(Duration::from_secs(5)) {
            return Some(result);
        }
        self.worker = None;
        None
    }

    fn receive_json(&mut self) -> Option<Option<Value>> {
        let Response::Json(value) = self.receive()? else {
            return None;
        };
        Some(value)
    }

    fn receive_scan(&mut self) -> Option<Vec<[usize; 2]>> {
        let Response::Scan(spans) = self.receive()? else {
            return None;
        };
        spans
    }

    fn json(&mut self, request: Request, sql: &str) -> Option<Value> {
        if cfg!(test) {
            return parse_request(&request.mode(), sql, self.version);
        }
        self.start_request(request, sql)?;
        self.receive_json()?
    }

    pub(crate) fn sql(&mut self, sql: &str) -> Option<Value> {
        self.json(Request::Sql, sql)
    }
    pub(super) fn sql_scan(&mut self, sql: &str) -> Option<(Value, Vec<[usize; 2]>)> {
        if cfg!(test) {
            return Some((self.sql(sql)?, scan_tokens(sql)?));
        }
        self.start_request(Request::SqlScan, sql)?;
        let tree = self.receive_json()?;
        // Drain the scan reply even when the worker could not parse the SQL.
        let spans = self.receive_scan()?;
        Some((tree?, spans))
    }
    pub(super) fn sql_rejected(&mut self, sql: &str) -> Option<bool> {
        self.json(Request::SqlRejected, sql)?.as_bool()
    }
    pub(super) fn pl_error(&mut self, sql: &str) -> Result<Value, String> {
        let mut response = self
            .json(Request::PlResult, sql)
            .ok_or("native parser unavailable")?;
        if let Some(tree) = response.get_mut("tree") {
            Ok(tree.take())
        } else {
            Err(response["error"]
                .as_str()
                .unwrap_or("native parser unavailable")
                .into())
        }
    }
    pub(crate) fn scan(&mut self, sql: &str) -> Option<Vec<[usize; 2]>> {
        if cfg!(test) {
            #[cfg(test)]
            {
                self.scans += 1;
            }
            return scan_tokens(sql);
        }
        self.start_request(Request::Scan, sql)?;
        self.receive_scan()
    }
}
