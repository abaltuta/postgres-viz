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
pub(super) use modern::returning_aliases;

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
    // libpg_query 18.1.0 emits an extra '}' for each unsupported trigger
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

#[test]
fn upstream_trigger_json_still_needs_repair() {
    // https://github.com/pganalyze/pg_query.rs/issues/87
    let sql = "CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$";
    match pg_query::parse_plpgsql(sql) {
        Err(pg_query::Error::InvalidJson(_)) => {}
        Ok(_) => panic!(
            "Upstream fixed trigger JSON. Replace parse_pl with pg_query::parse_plpgsql and remove its PL/pgSQL C bindings and this test."
        ),
        Err(err) => panic!("Expected invalid trigger JSON, got {err}"),
    }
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
        let mut aliases = false;
        let mut bytes = tree.iter();
        while let Some(&byte) = bytes.next() {
            match byte {
                b'\n' => return None,
                b'\\' if in_string => {
                    bytes.next();
                }
                b'"' => {
                    aliases |= !in_string && bytes.as_slice().starts_with(b"ReturningOption\":");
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
        if aliases
            && modern::validate_aliases(serde_json::from_slice(tree).ok()?, version).is_none()
        {
            return Some(output.write_all(b"null"));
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
        let (request, version, sql): (Request, i32, String) = serde_json::from_str(&line)?;
        match request {
            Request::Scan | Request::SqlScan => {
                if matches!(request, Request::SqlScan) {
                    write_sql(&mut output, &sql, version)?;
                    output.write_all(b"\n")?;
                }
                serde_json::to_writer(&mut output, &scan_tokens(&sql))?;
            }
            Request::Sql => write_sql(&mut output, &sql, version)?,
            Request::SqlRejected | Request::PlResult => {
                serde_json::to_writer(&mut output, &parse_request(request, &sql, version))?;
            }
        }
        output.write_all(b"\n")?;
        output.flush()?;
        line.clear();
    }
    Ok(())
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

fn parse_request(request: Request, sql: &str, version: i32) -> Option<Value> {
    match request {
        Request::Sql => match sql_json(sql) {
            Some(tree) => modern::validate_aliases(tree, version),
            None => modern::sql(sql, version),
        },
        Request::SqlRejected => match pg_query::parse(sql, 0) {
            Ok(_) => Some(false.into()),
            Err(pg_query::Error::Parse(_)) => Some(modern::sql(sql, version).is_none().into()),
            Err(_) => None,
        },
        Request::PlResult => {
            let result = parse_pl(sql).or_else(|err| match err {
                pg_query::Error::Parse(ref message) => {
                    modern::pl(sql, version, message).unwrap_or(Err(err))
                }
                _ => Err(err),
            });
            let mut reply = serde_json::json!({});
            match result {
                Ok(tree) => reply["tree"] = tree,
                Err(pg_query::Error::Parse(error)) => reply["error"] = error.into(),
                Err(_) => return None,
            }
            Some(reply)
        }
        Request::Scan | Request::SqlScan => unreachable!(),
    }
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Request {
    Sql,
    SqlScan,
    Scan,
    SqlRejected,
    PlResult,
}

impl Request {
    fn read(self, input: &mut impl BufRead, line: &mut String) -> io::Result<Response> {
        let json = match self {
            Self::Scan => None,
            _ => read_reply(input, line)?,
        };
        let tokens = match self {
            Self::Scan | Self::SqlScan => read_reply(input, line)?,
            _ => None,
        };
        Ok(Response { json, tokens })
    }
}

struct Response {
    json: Option<Value>,
    tokens: Option<Vec<[usize; 2]>>,
}

fn read_reply<T: DeserializeOwned>(input: &mut impl BufRead, line: &mut String) -> io::Result<T> {
    line.clear();
    input.read_line(line)?;
    if !line.ends_with('\n') {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(serde_json::from_str(line)?)
}

struct Worker {
    child: Child,
    request: SyncSender<(Request, i32, String)>,
    response: Receiver<Response>,
    thread: Option<JoinHandle<()>>,
    count: usize,
}

#[test]
fn second_worker_start_failure_reaches_the_primary_parser() {
    let missing = tempfile::tempdir().unwrap().path().join("missing-worker");
    let mut parser = Parser::new(160000, &missing);
    let mut items = [&Value::Null; 64];
    items[63] = &Value::Bool(true);
    let result = super::batch(
        &items,
        &mut parser,
        &mut super::AnalysisResult::default(),
        |rows, p, _| {
            if rows.last()?.as_bool() == Some(true) {
                p.request(Request::SqlScan, "SELECT 1")?;
            }
            Some(())
        },
    );
    assert!(result.is_none());
    assert_eq!(parser.failure, Some("cannot start parser worker"));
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
            let mut line = String::new();
            for (request, version, sql) in requests {
                if serde_json::to_writer(&mut input, &(request, version, sql)).is_err()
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

pub(crate) struct Parser {
    executable: std::path::PathBuf,
    worker: Option<Worker>,
    pub(crate) failure: Option<&'static str>,
    version: i32,
    #[cfg(test)]
    pub(super) scans: usize,
}

impl Parser {
    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self::for_version(0)
    }
    #[cfg(test)]
    pub(crate) fn for_version(version: i32) -> Self {
        Self::new(version, std::path::Path::new(""))
    }
    pub(crate) fn new(version: i32, executable: &std::path::Path) -> Self {
        Self {
            executable: executable.to_owned(),
            worker: None,
            failure: None,
            version,
            #[cfg(test)]
            scans: 0,
        }
    }
    pub(super) fn fork(&self) -> Self {
        Self::new(self.version, &self.executable)
    }
    fn request(&mut self, request: Request, sql: &str) -> Option<Response> {
        if self.failure.is_some() {
            return None;
        }
        if self.worker.as_ref().is_none_or(|w| w.count >= 500) {
            self.worker = Worker::start(&self.executable);
        }
        let Some(worker) = self.worker.as_mut() else {
            self.failure = Some("cannot start parser worker");
            return None;
        };
        worker.count += 1;
        let reply = worker
            .request
            .send((request, self.version, sql.to_owned()))
            .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            .and_then(|()| worker.response.recv_timeout(Duration::from_secs(5)));
        self.failure = Some(match reply {
            Ok(result) => return Some(result),
            Err(mpsc::RecvTimeoutError::Timeout) => "parser worker timed out after 5 seconds",
            Err(mpsc::RecvTimeoutError::Disconnected) => "parser worker communication failed",
        });
        self.worker = None;
        None
    }

    fn json(&mut self, request: Request, sql: &str) -> Option<Value> {
        if cfg!(test) {
            return parse_request(request, sql, self.version);
        }
        self.request(request, sql)?.json
    }

    pub(crate) fn sql(&mut self, sql: &str) -> Option<Value> {
        self.json(Request::Sql, sql)
    }
    pub(super) fn sql_scan(&mut self, sql: &str) -> Option<(Value, Vec<[usize; 2]>)> {
        if cfg!(test) {
            return Some((self.sql(sql)?, self.scan(sql)?));
        }
        let reply = self.request(Request::SqlScan, sql)?;
        Some((reply.json?, reply.tokens?))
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
        self.request(Request::Scan, sql)?.tokens
    }
}
