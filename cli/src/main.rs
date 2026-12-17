mod args;
mod web;

use args::Args;
use postgres_viz_core::{self as viz, snapshot};
use std::io::{self, BufWriter, Write};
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

fn run() -> Result<ExitCode, Vec<u8>> {
    if std::env::args().nth(1).as_deref() == Some("__native-parser") {
        return viz::parser_worker()
            .map(|()| ExitCode::SUCCESS)
            .map_err(|e| e.to_string().into_bytes());
    }
    let args = Args::parse(std::env::args().skip(1).collect())?;
    let pos = &args.positional[..];
    let output = args.get("out").filter(|s| !s.is_empty());
    let result = match args.command.as_str() {
        "help" => {
            println!("{}", args::USAGE);
            Ok(())
        }
        "diff" => {
            let [before, after] = pos else {
                return Err("diff requires two snapshot files: BEFORE AFTER".into());
            };
            let read = |file: &str| std::fs::read(file).map_err(|e| path_error("open", file, e));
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
            let worker = std::env::current_exe().map_err(|e| e.to_string())?;
            let result = viz::scan(
                viz::connect(&conn, |name| std::env::var_os(name))?,
                args.values("schema"),
                args.values("exclude-schema"),
                !args.enabled("no-fks"),
                &worker,
            )?;
            present_snapshot(&result, output, args.enabled("no-browser"))
        }
        command => {
            let file = match command {
                "find" if pos.len() == 1 && !pos[0].is_empty() => args.get("file"),
                "refs" | "impact"
                    if pos.is_empty()
                        && (args.get("column").is_some() ^ args.get("object").is_some())
                        && args
                            .get("column")
                            .or(args.get("object"))
                            .is_some_and(|s| !s.is_empty()) =>
                {
                    args.get("file")
                }
                "open" | "export-structure" if pos.len() == 1 => Some(pos[0].as_str()),
                _ => None,
            }
            .filter(|f| !f.is_empty())
            .ok_or_else(|| match command {
                "find" => "find requires --file and one non-empty search term".into(),
                "refs" | "impact" => {
                    format!("{command} requires --file and exactly one of --column or --object")
                }
                c => format!("{c} expects one snapshot file"),
            })?;
            if command == "export-structure" && output.is_none() {
                return Err("export-structure requires --out FILE".into());
            }
            let bytes = std::fs::read(file).map_err(|e| path_error("open", file, e))?;
            let worker = std::env::current_exe().map_err(|e| e.to_string())?;
            let query = || snapshot::read_query(&bytes, &worker);
            match command {
                "open" => {
                    snapshot::validate_for_open(&bytes)?;
                    web::serve(bytes, !args.enabled("no-browser"))
                }
                "export-structure" => {
                    let data = snapshot::read_structure(&bytes)?;
                    let dest = output.unwrap();
                    match same_file::is_same_file(file, dest) {
                        Ok(true) => {
                            return Err(
                                "choose a different output file to preserve the original snapshot"
                                    .into(),
                            );
                        }
                        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                            return Err(path_error("stat", dest, e).into_bytes());
                        }
                        _ => {}
                    }
                    save_with(dest, |writer| data.write(writer))
                }
                "find" => print_output(query()?.find(&pos[0])?),
                "refs" => print_output(query()?.refs(
                    args.get("column").or(args.get("object")).unwrap(),
                    args.get("column").is_some(),
                    args.get("direction").unwrap_or("incoming"),
                    args.get("depth").unwrap_or("2").parse().unwrap_or(0),
                    args.enabled("json"),
                )?),
                "impact" => {
                    if args.values("to-column").len() + args.values("to-object").len() > 1 {
                        return Err("specify only one --to-column or --to-object".into());
                    }
                    let target = args
                        .get("to-column")
                        .or(args.get("to-object"))
                        .map(|s| (s, args.get("to-column").is_some()));
                    if let Some(("", _)) = target {
                        return Err("impact requires a non-empty destination".into());
                    }
                    print_output(query()?.impact(
                        args.get("column").or(args.get("object")).unwrap(),
                        args.get("column").is_some(),
                        args.get("direction").unwrap_or("incoming"),
                        args.get("depth").map(|depth| depth.parse().unwrap_or(0)),
                        args.enabled("json"),
                        snapshot::ImpactOptions {
                            target,
                            object_scope: args.enabled("object-scope"),
                        },
                    )?)
                }
                _ => unreachable!(),
            }
        }
    };
    result
        .map(|()| ExitCode::SUCCESS)
        .map_err(String::into_bytes)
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
        let _ = std::io::stderr()
            .lock()
            .write_all(&[b"postgres-viz: ".as_slice(), &e, b"\n"].concat());
        ExitCode::FAILURE
    })
}
