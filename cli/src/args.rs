use std::collections::BTreeMap;

pub const USAGE: &str = "Usage:
  postgres-viz [POSTGRESQL_URI] [--no-browser]
  postgres-viz scan [POSTGRESQL_URI] --out FILE [--schema NAME ...] [--exclude-schema NAME ...] [--no-fks]
  postgres-viz open FILE [--no-browser]
  postgres-viz redact FILE --out FILE
  postgres-viz diff BEFORE AFTER [--definitions] [--require-definitions] [--json] [--check]
  postgres-viz find --file FILE TERM
  postgres-viz review --file FILE MIGRATION.sql|- [--json]
  postgres-viz mcp --file FILE
  postgres-viz refs --file FILE (--column SCHEMA.TABLE.COLUMN | --object SELECTOR) [--direction incoming|outgoing] [--depth 1|2] [--json]
  postgres-viz impact --file FILE (--column SCHEMA.TABLE.COLUMN | --object SELECTOR) [--to-column SCHEMA.TABLE.COLUMN | --to-object SELECTOR | --object-scope] [--direction incoming|outgoing] [--depth N] [--json]
  postgres-viz demo [--no-browser]

With a connection, capture the database and open the viewer. DATABASE_URL supplies
the connection when omitted. The viewer prints a loopback URL and serves until
interrupted. Use double quotes around case-sensitive SQL identifiers.
Use --flag=false to disable a switch, for example --json=false.
Repeat --schema NAME to select multiple schemas. Linked routines can come from
other schemas. Use --exclude-schema NAME to skip them.
--schema takes precedence over --exclude-schema for the same name.
Foreign keys require both tables in scope.
--no-fks omits foreign key constraints and their relationships.
redact removes SQL definitions, object details, evidence, diagnostics and the database
identity. Database, schema, object and column names remain visible.
refs starts at the selected endpoint and shows paths up to two hops away.
impact --object also starts at its columns and direct child objects.
impact --to-column or --to-object returns one shortest recorded path.
--object-scope expands reached views for incoming object checks only.
diff --require-definitions implies --definitions and rejects incomplete comparisons.
diff --check exits 2 for changes, 1 for errors, and 0 for no changes.";

#[derive(Default)]
pub struct Args {
    pub command: String,
    pub positional: Vec<String>,
    flags: BTreeMap<String, Vec<String>>,
}

impl Args {
    pub fn parse(args: Vec<String>) -> Result<Self, String> {
        let mut args = args.into_iter().peekable();
        let command = match args.peek().map(String::as_str) {
            Some("help") => {
                return Ok(Self {
                    command: "help".into(),
                    ..Self::default()
                });
            }
            Some(
                "scan" | "open" | "redact" | "find" | "refs" | "impact" | "diff" | "demo"
                | "review" | "mcp",
            ) => args.next().unwrap(),
            _ => "view".into(),
        };
        let mut out = Self {
            command,
            ..Self::default()
        };
        while let Some(arg) = args.next() {
            if arg == "--" {
                out.positional.extend(args);
                break;
            }
            if arg == "--help" || arg == "-h" {
                out.command = "help".into();
                break;
            }
            if !arg.starts_with('-') || arg == "-" {
                out.positional.push(arg);
                continue;
            }
            let flag = arg.trim_start_matches('-');
            let (key, assigned) = flag
                .split_once('=')
                .map_or((flag, None), |(k, v)| (k, Some(v)));
            let boolean = match (key, out.command.as_str()) {
                ("no-browser", "demo" | "open" | "view")
                | ("no-fks", "scan" | "view")
                | ("definitions" | "require-definitions" | "check", "diff")
                | ("object-scope", "impact")
                | ("json", "refs" | "impact" | "diff" | "review") => true,
                ("schema" | "exclude-schema", "scan" | "view")
                | ("out", "scan" | "redact")
                | ("file", "refs" | "impact" | "find" | "mcp" | "review")
                | ("to-column" | "to-object", "impact")
                | ("column" | "object" | "depth" | "direction", "refs" | "impact") => false,
                _ => return Err("unknown option; see --help".into()),
            };
            let value = if boolean {
                match assigned.unwrap_or("true") {
                    "1" | "t" | "T" | "true" | "TRUE" | "True" => "true".into(),
                    "0" | "f" | "F" | "false" | "FALSE" | "False" => "false".into(),
                    _ => return Err("invalid option value; see --help".into()),
                }
            } else {
                assigned
                    .map(str::to_owned)
                    .or_else(|| args.next())
                    .ok_or_else(|| format!("--{key} requires a value"))?
            };
            if value.is_empty() && matches!(key, "schema" | "exclude-schema") {
                return Err(format!("--{key} requires a non-empty schema name"));
            }
            out.flags.entry(key.to_owned()).or_default().push(value);
        }
        Ok(out)
    }

    pub fn values(&self, key: &str) -> &[String] {
        self.flags.get(key).map(Vec::as_slice).unwrap_or_default()
    }
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values(key).last().map(String::as_str)
    }
    pub fn enabled(&self, key: &str) -> bool {
        self.get(key) == Some("true")
    }
}
