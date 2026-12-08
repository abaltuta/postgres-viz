use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'";

fn respond(mut stream: TcpStream, host: &str, data: &[u8]) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(&stream);
    let mut request = Vec::new();
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() || request.len() + buffer.len() > 32768 {
            return Ok(());
        }
        request.extend_from_slice(buffer);
        let n = buffer.len();
        reader.consume(n);
        if request.windows(4).any(|s| s == b"\r\n\r\n") {
            break;
        }
    }
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut message = httparse::Request::new(&mut headers);
    if !matches!(message.parse(&request), Ok(httparse::Status::Complete(_))) {
        return Ok(());
    }
    let mut hosts = message
        .headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("host"));
    let method = message.method.unwrap_or_default();
    let path = message
        .path
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default();
    let (status, mime, body): (&str, &str, &[u8]) =
        if hosts.next().map(|h| h.value) != Some(host.as_bytes()) || hosts.next().is_some() {
            ("403 Forbidden", "text/plain", b"Invalid host\n")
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
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let host = Arc::new(
        listener
            .local_addr()
            .map_err(|e| e.to_string())?
            .to_string(),
    );
    let data = Arc::new(data);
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
    for connection in listener.incoming() {
        let stream = connection.map_err(|e| e.to_string())?;
        let (host, data) = (host.clone(), data.clone());
        thread::spawn(move || {
            let _ = respond(stream, &host, &data);
        });
    }
    Ok(())
}
