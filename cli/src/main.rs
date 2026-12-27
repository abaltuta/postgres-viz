mod args;
mod mcp;
mod web;

use args::Args;
use postgres_viz_core::{self as viz, snapshot};
use std::io::{self, BufWriter, Read, Write};
use std::path::Path;
use std::process::ExitCode;

fn present_snapshot(
    data: &serde_json::Value,
    output: Option<&str>,
    no_browser: bool,
) -> Result<(), String> {
    snapshot::validate(data)?;
    for msg in data["diagnostics"]["warnings"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let Some(msg) = msg.as_str() {
            eprintln!("{msg}");
        }
    }
    if let Some(path) = output {
        save_with(path, |writer| viz::write_snapshot(writer, data))
    } else {
        web::serve(viz::marshal_snapshot(data), !no_browser)
    }
}

fn save_with(
    path: &str,
    write: impl FnOnce(&mut BufWriter<&mut std::fs::File>) -> io::Result<()>,
) -> Result<(), String> {
    let dir = Path::new(path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    {
        let mut writer = BufWriter::with_capacity(65536, tmp.as_file_mut());
        write(&mut writer)
            .and_then(|_| writer.flush())
            .map_err(|e| e.to_string())?;
    }
    tmp.as_file().sync_all().map_err(|e| e.to_string())?;
    tmp.persist(path).map_err(|e| e.to_string())?;
    eprintln!("Saved {path}");
    Ok(())
}

fn run() -> Result<ExitCode, String> {
    if std::env::args().nth(1).as_deref() == Some("__native-parser") {
        return viz::parser_worker()
            .map(|()| ExitCode::SUCCESS)
            .map_err(|e| e.to_string());
    }
    let args = Args::parse(std::env::args().skip(1).collect())?;
    let pos = &args.positional[..];
    let output = args.get("out").filter(|s| !s.is_empty());
    let read = |file: &str| std::fs::read(file).map_err(|e| path_error("open", file, e));
    let result = match args.command.as_str() {
        "help" => {
            println!("{}", args::USAGE);
            Ok(())
        }
        command @ ("review" | "mcp") => {
            let file = args.get("file").ok_or("expected --file SNAPSHOT")?;
            let bytes = read(file)?;
            let worker_path = std::env::current_exe().map_err(|e| e.to_string())?;
            let query = snapshot::read_query(&bytes, &worker_path)?;
            match (command, pos) {
                ("mcp", []) => mcp::serve(&query.reviewer()).map_err(|e| e.to_string()),
                ("review", [path]) => {
                    let sql = if path == "-" {
                        read_sql(io::stdin())?
                    } else {
                        read_sql(
                            std::fs::File::open(path).map_err(|e| path_error("open", path, e))?,
                        )?
                    };
                    let report = query.review(&sql)?;
                    print_review(&report, args.enabled("json")).map_err(|e| e.to_string())
                }
                _ => Err(format!("invalid arguments for {command}; see --help")),
            }
        }
        "diff" => {
            let [before, after] = pos else {
                return Err("diff requires two snapshot files: BEFORE AFTER".into());
            };
            let (output, changed) = snapshot::diff(
                &read(before)?,
                &read(after)?,
                args.enabled("definitions"),
                args.enabled("require-definitions"),
                args.enabled("json"),
            )?;
            print_output(output)?;
            return Ok(if changed && args.enabled("check") {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            });
        }
        "demo" => {
            if !pos.is_empty() {
                return Err("demo takes no positional arguments".into());
            }
            web::serve(
                include_bytes!("../../examples/commerce/commerce.pgviz.json").to_vec(),
                !args.enabled("no-browser"),
            )
        }
        "scan" | "view" => {
            if pos.len() > 1 {
                return Err("expected a single PostgreSQL URI".into());
            }
            let conn = pos
                .first()
                .cloned()
                .or_else(|| std::env::var("DATABASE_URL").ok())
                .unwrap_or_default();
            if conn.is_empty() {
                return Err("provide a PostgreSQL URI or set DATABASE_URL; see --help".into());
            }
            if !conn.starts_with("postgresql://") && !conn.starts_with("postgres://") {
                return Err("expected a postgresql:// or postgres:// connection URI".into());
            }
            if args.command == "scan" && output.is_none() {
                return Err("scan requires --out FILE".into());
            }
            let worker_path = std::env::current_exe().map_err(|e| e.to_string())?;
            let snapshot = viz::scan(
                viz::connect(&conn, |name| std::env::var_os(name))?,
                args.values("schema"),
                args.values("exclude-schema"),
                !args.enabled("no-fks"),
                &worker_path,
            )?;
            present_snapshot(&snapshot, output, args.enabled("no-browser"))
        }
        command @ ("open" | "export-structure") => {
            let file = match pos {
                [file] if !file.is_empty() => file,
                _ => return Err(format!("{command} expects one snapshot file")),
            };
            if command == "open" {
                let bytes = read(file)?;
                web::serve(bytes, !args.enabled("no-browser"))
            } else {
                let dest = output.ok_or("export-structure requires --out FILE")?;
                let bytes = read(file)?;
                let data = snapshot::read_structure(&bytes)?;
                match same_file::is_same_file(file, dest) {
                    Ok(true) => {
                        return Err(
                            "choose a different output file to preserve the original snapshot"
                                .into(),
                        );
                    }
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        return Err(path_error("stat", dest, e));
                    }
                    _ => {}
                }
                save_with(dest, |writer| data.write(writer))
            }
        }
        "find" => {
            let (file, term) = match (args.get("file"), pos) {
                (Some(file), [term]) if !file.is_empty() && !term.is_empty() => (file, term),
                _ => return Err("find requires --file and one non-empty search term".into()),
            };
            let bytes = read(file)?;
            print_output(snapshot::read_query(&bytes, Path::new(""))?.find(term)?)
        }
        command @ ("refs" | "impact") => {
            let file = args.get("file").unwrap_or_default();
            let selector = match (args.values("column"), args.values("object")) {
                ([name], []) => Some((name.as_str(), true)),
                ([], [name]) => Some((name.as_str(), false)),
                _ => None,
            };
            let (name, column) = selector
                .filter(|(name, _)| !name.is_empty() && !file.is_empty() && pos.is_empty())
                .ok_or_else(|| {
                    format!("{command} requires --file and exactly one of --column or --object")
                })?;
            let bytes = read(file)?;
            let direction = args.get("direction").unwrap_or("incoming");
            let depth = args.get("depth").map(|value| value.parse().unwrap_or(0));
            let json = args.enabled("json");
            let target = match (args.values("to-column"), args.values("to-object")) {
                ([], []) => None,
                ([name], []) => Some((name.as_str(), true)),
                ([], [name]) => Some((name.as_str(), false)),
                _ => return Err("specify only one --to-column or --to-object".into()),
            };
            if let Some(("", _)) = target {
                return Err("impact requires a non-empty destination".into());
            }
            let worker_path = if column || matches!(target, Some((_, true))) {
                std::env::current_exe().map_err(|e| e.to_string())?
            } else {
                Default::default()
            };
            let query = snapshot::read_query(&bytes, &worker_path)?;
            if command == "refs" {
                print_output(query.refs(name, column, direction, depth.unwrap_or(2), json)?)
            } else {
                let options = snapshot::ImpactOptions {
                    target,
                    object_scope: args.enabled("object-scope"),
                };
                print_output(query.impact(name, column, direction, depth, json, options)?)
            }
        }
        _ => unreachable!(),
    };
    result.map(|()| ExitCode::SUCCESS)
}

fn read_sql(source: impl Read) -> Result<String, String> {
    let mut bytes = Vec::new();
    source
        .take(snapshot::MAX_MIGRATION_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    // The extra byte can be the first byte of a multibyte character.
    if bytes.len() > snapshot::MAX_MIGRATION_BYTES {
        return Err("Migration exceeds 1 MiB".into());
    }
    String::from_utf8(bytes).map_err(|_| "Expected UTF-8 SQL".into())
}

fn print_review(report: &serde_json::Value, json: bool) -> io::Result<()> {
    let mut out = BufWriter::new(io::stdout().lock());
    if json {
        serde_json::to_writer(&mut out, report)?;
        writeln!(out)?;
        return out.flush();
    }
    writeln!(
        out,
        "{} · {}",
        report["database"],
        report["scope"].as_str().unwrap()
    )?;
    if report["partial"] == true {
        writeln!(
            out,
            "Partial review. Check coverage before relying on these results."
        )?;
    }
    for issue in report["issues"].as_array().unwrap() {
        write!(out, "! ")?;
        if let Some(statement) = issue.get("statement") {
            write!(out, "Statement {statement}, action {}  ", issue["action"])?;
        }
        writeln!(out, "{}", issue["message"])?;
    }
    for c in report["changes"].as_array().unwrap() {
        write!(
            out,
            "\nStatement {}, action {}  {} {}",
            c["statement"],
            c["action"],
            c["operation"].as_str().unwrap(),
            c["target"]["name"]
        )?;
        if !c["after"].is_null() {
            write!(out, "  {} -> {}", c["before"], c["after"])?;
        }
        writeln!(out)?;
        let rows = c["affected"].as_array().unwrap();
        if rows.is_empty() {
            writeln!(out, "  No recorded dependents.")?;
        }
        for r in rows {
            writeln!(
                out,
                "  Hop {}  {}{} via {} ({})  {}",
                r["depth"],
                if r["possible"] == true {
                    "[possible] "
                } else if r["effect"] == "potential_blocker" {
                    "[potential blocker] "
                } else {
                    ""
                },
                r["name"],
                r["via"],
                r["relationship"]["kind"],
                r["reason"].as_str().unwrap()
            )?;
        }
    }
    out.flush()
}

fn path_error(operation: &str, path: &str, error: std::io::Error) -> String {
    let message = error.to_string();
    let message = message
        .split_once(" (os error ")
        .map_or(message.as_str(), |(text, _)| text);
    format!("{operation} {path}: {}", message.to_lowercase())
}

fn print_output(s: String) -> Result<(), String> {
    std::io::stdout()
        .lock()
        .write_all(s.as_bytes())
        .map_err(|e| e.to_string())
}

fn main() -> ExitCode {
    run().unwrap_or_else(|e| {
        let _ = writeln!(std::io::stderr().lock(), "postgres-viz: {e}");
        ExitCode::FAILURE
    })
}
