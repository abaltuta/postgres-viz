use postgres_viz_core::snapshot::{self, Reviewer};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::thread;
use std::time::Duration;

const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'";

fn respond(
    mut stream: TcpStream,
    host: &str,
    data: &[u8],
    reviewer: &Reviewer<'_>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(&stream);
    let mut request = Vec::new();
    let mut head = reader.by_ref().take(32 * 1024);
    while !request.ends_with(b"\r\n\r\n") {
        if head.read_until(b'\n', &mut request)? == 0 {
            return Ok(());
        }
    }
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut message = httparse::Request::new(&mut headers);
    let Ok(httparse::Status::Complete(start)) = message.parse(&request) else {
        return Ok(());
    };
    if start != request.len() {
        return Ok(());
    }
    let header = |name: &str| {
        let mut values = message
            .headers
            .iter()
            .filter(|h| h.name.eq_ignore_ascii_case(name));
        let value = values.next()?;
        if values.next().is_some() {
            return None;
        }
        std::str::from_utf8(value.value).ok()
    };
    let method = message.method.unwrap_or_default();
    let path = message
        .path
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default();
    let review;
    let (status, mime, body): (&str, &str, &[u8]) = if header("host") != Some(host) {
        ("403 Forbidden", "text/plain", b"Invalid host\n")
    } else if method == "POST" && path == "/review" {
        if header("origin") != Some(format!("http://{host}").as_str())
            || header("content-type") != Some("application/sql")
        {
            (
                "403 Forbidden",
                "text/plain",
                b"Invalid review origin or content type",
            )
        } else if let Some(size) = header("content-length")
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|n| *n <= postgres_viz_core::snapshot::MAX_MIGRATION_BYTES)
        {
            let mut sql = vec![0; size];
            reader.read_exact(&mut sql)?;
            let report = std::str::from_utf8(&sql)
                .map_err(|_| "Expected UTF-8 SQL".to_string())
                .and_then(|sql| reviewer.review(sql));
            match report {
                Ok(value) => {
                    review = value.to_string();
                    ("200 OK", "application/json", review.as_bytes())
                }
                Err(message) => {
                    review = message;
                    ("400 Bad Request", "text/plain", review.as_bytes())
                }
            }
        } else {
            (
                "413 Content Too Large",
                "text/plain",
                b"Expected at most 1 MiB of SQL",
            )
        }
    } else if !matches!(method, "GET" | "HEAD") {
        ("405 Method Not Allowed", "text/plain", b"")
    } else {
        match path {
            "/" | "/index.html" => (
                "200 OK",
                "text/html",
                include_bytes!("../../dist/viewer/index.html"),
            ),
            "/main.js" => (
                "200 OK",
                "text/javascript",
                include_bytes!("../../dist/viewer/main.js"),
            ),
            "/style.css" => (
                "200 OK",
                "text/css",
                include_bytes!("../../dist/viewer/style.css"),
            ),
            "/snapshot.json" => ("200 OK", "application/json", data),
            _ => ("404 Not Found", "text/plain", b"404 page not found\n"),
        }
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {mime}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: {CSP}\r\nConnection: close\r\n",
        body.len()
    )?;
    if status.starts_with("405") {
        stream.write_all(b"Allow: GET, HEAD\r\n")?;
    }
    stream.write_all(b"\r\n")?;
    if method != "HEAD" {
        stream.write_all(body)?;
    }
    Ok(())
}

pub fn serve(data: Vec<u8>, browser: bool) -> Result<(), String> {
    let worker_path = std::env::current_exe().map_err(|e| e.to_string())?;
    let query = snapshot::read_query(&data, &worker_path)?;
    let reviewer = query.reviewer();
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let host = listener
        .local_addr()
        .map_err(|e| e.to_string())?
        .to_string();
    let url = format!("http://{host}/?source=cli");
    ctrlc::set_handler(|| std::process::exit(0)).map_err(|e| e.to_string())?;
    println!("{url}");
    if browser {
        thread::spawn(move || {
            let cmd = if cfg!(target_os = "macos") {
                "open"
            } else if cfg!(windows) {
                "rundll32"
            } else {
                "xdg-open"
            };
            let mut launcher = Command::new(cmd);
            if cfg!(windows) {
                launcher.arg("url.dll,FileProtocolHandler");
            }
            if !launcher.arg(url).output().is_ok_and(|o| o.status.success()) {
                eprintln!("Open the printed URL in your browser.");
            }
        });
    }
    thread::scope(|scope| {
        for connection in listener.incoming() {
            let stream = connection.map_err(|e| e.to_string())?;
            scope.spawn(|| {
                let _ = respond(stream, &host, &data, &reviewer);
            });
        }
        Ok(())
    })
}
