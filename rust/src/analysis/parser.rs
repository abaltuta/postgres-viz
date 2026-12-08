use serde_json::Value;
use std::ffi::{CStr, CString, c_char, c_void};
use std::io::{self, BufRead, BufReader, Write};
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
unsafe extern "C" {
    fn pg_query_parse(sql: *const c_char) -> RawResult;
    fn pg_query_free_parse_result(result: RawResult);
}

fn sql_json(sql: &str) -> Option<Value> {
    let c = CString::new(sql).ok()?;
    // Both functions use the exact pg_query.h struct from the pinned crate.
    // The bytes belong to result until the matching free call below.
    unsafe {
        let result = pg_query_parse(c.as_ptr());
        let tree = if result.error.is_null() && !result.tree.is_null() {
            serde_json::from_slice(CStr::from_ptr(result.tree).to_bytes()).ok()
        } else {
            None
        };
        pg_query_free_parse_result(result);
        tree
    }
}

pub(crate) fn worker() -> io::Result<()> {
    let mut output = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let (mode, sql): (Value, String) = serde_json::from_str(&line?)?;
        let tree = parse_request(&mode, &sql);
        serde_json::to_writer(&mut output, &tree)?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
    Ok(())
}

fn parse_request(mode: &Value, sql: &str) -> Option<Value> {
    let (mode, version) = if let Some(spec) = mode.as_array() {
        (spec.first()?, spec.get(1)?.as_i64()? as i32)
    } else {
        (mode, 0)
    };
    let parse_sql = || sql_json(sql).or_else(|| modern::sql(sql, version));
    let parse_pl = || {
        pg_query::parse_plpgsql(sql).or_else(|err| match err {
            pg_query::Error::Parse(_) => modern::pl(sql, version).unwrap_or(Err(err)),
            _ => Err(err),
        })
    };
    if *mode == true {
        parse_pl().ok()
    } else if *mode == "sql_rejected" {
        match pg_query::parse(sql) {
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
    } else if *mode == "scan" {
        pg_query::scan(sql).ok().map(|scan| {
            let tokens: Vec<_> = scan
                .tokens
                .iter()
                .filter(|t| {
                    !matches!(
                        t.token(),
                        pg_query::protobuf::Token::SqlComment | pg_query::protobuf::Token::CComment
                    )
                })
                .map(|t| [t.start, t.end])
                .collect();
            serde_json::json!(tokens)
        })
    } else {
        parse_sql()
    }
}

struct Worker {
    child: Child,
    request: SyncSender<(Value, String)>,
    response: Receiver<Value>,
    thread: Option<JoinHandle<()>>,
    count: usize,
}

impl Worker {
    fn start() -> Option<Self> {
        let mut child = Command::new(std::env::current_exe().ok()?)
            .arg("__native-parser")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        let mut input = child.stdin.take()?;
        let mut output = BufReader::new(child.stdout.take()?);
        let (request, requests) = mpsc::sync_channel::<(Value, String)>(1);
        let (replies, response) = mpsc::channel();
        let thread = thread::spawn(move || {
            let mut line = Vec::new();
            for req in requests {
                line.clear();
                if serde_json::to_writer(&mut input, &req).is_err()
                    || input.write_all(b"\n").is_err()
                    || output.read_until(b'\n', &mut line).unwrap_or(0) == 0
                {
                    break;
                }
                let Ok(tree) = serde_json::from_slice(&line) else {
                    break;
                };
                if replies.send(tree).is_err() {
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

#[derive(Default)]
pub(crate) struct Parser {
    worker: Option<Worker>,
    version: i32,
}

impl Parser {
    pub(crate) fn new() -> Self {
        Self::default()
    }
    pub(crate) fn for_version(version: i32) -> Self {
        Self {
            worker: None,
            version,
        }
    }
    fn exchange(&mut self, mode: Value, sql: &str) -> Option<Value> {
        let mode = serde_json::json!([mode, self.version]);
        if cfg!(test) {
            return parse_request(&mode, sql);
        }
        if self.worker.as_ref().is_none_or(|w| w.count >= 500) {
            self.worker = Worker::start();
        }
        let worker = self.worker.as_mut()?;
        worker.count += 1;
        if worker.request.send((mode, sql.to_owned())).is_ok()
            && let Ok(result) = worker.response.recv_timeout(Duration::from_secs(5))
        {
            return (!result.is_null()).then_some(result);
        }
        self.worker = None;
        None
    }
    pub(crate) fn sql(&mut self, sql: &str) -> Option<Value> {
        self.exchange(false.into(), sql)
    }
    pub(super) fn sql_rejected(&mut self, sql: &str) -> Option<bool> {
        self.exchange("sql_rejected".into(), sql)?.as_bool()
    }
    pub(super) fn pl_error(&mut self, sql: &str) -> Result<Value, String> {
        let mut response = self
            .exchange("pl_result".into(), sql)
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
        serde_json::from_value(self.exchange("scan".into(), sql)?).ok()
    }
}
