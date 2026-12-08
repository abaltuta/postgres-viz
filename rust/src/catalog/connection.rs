use super::{CONNECT_ERROR, stage};
use postgres::config::{Host, SslMode};
use postgres::{Client, Config};
use postgres_native_tls::MakeTlsConnector;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

type Settings = BTreeMap<String, String>;

const ENV: &[(&str, &str)] = &[
    ("PGHOST", "host"),
    ("PGPORT", "port"),
    ("PGDATABASE", "dbname"),
    ("PGUSER", "user"),
    ("PGPASSWORD", "password"),
    ("PGPASSFILE", "passfile"),
    ("PGSERVICE", "service"),
    ("PGSERVICEFILE", "servicefile"),
    ("PGSSLMODE", "sslmode"),
    ("PGSSLROOTCERT", "sslrootcert"),
    ("PGSSLCERT", "sslcert"),
    ("PGSSLKEY", "sslkey"),
    ("PGSSLPASSWORD", "sslpassword"),
    ("PGSSLSNI", "sslsni"),
    ("PGSSLCERTMODE", "sslcertmode"),
    ("PGSSLNEGOTIATION", "sslnegotiation"),
    ("PGAPPNAME", "application_name"),
    ("PGCONNECT_TIMEOUT", "connect_timeout"),
    ("PGTARGETSESSIONATTRS", "target_session_attrs"),
    ("PGOPTIONS", "options"),
    ("PGCHANNELBINDING", "channel_binding"),
];

fn key(name: &str) -> &str {
    if name == "database" { "dbname" } else { name }
}

fn put(settings: &mut Settings, name: &str, value: impl Into<String>) {
    settings.insert(key(name).into(), value.into());
}

fn service_settings(contents: &str, name: &str) -> Option<Settings> {
    let mut matched = false;
    let mut inside_section = false;
    let mut settings = None;
    for line in contents.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            inside_section = true;
            matched = section == name;
            if matched {
                settings = Some(Settings::new());
            }
        } else if inside_section {
            let (name, value) = line.split_once('=')?;
            if matched {
                put(settings.as_mut().unwrap(), name.trim(), value.trim());
            }
        } else {
            return None;
        }
    }
    settings
}

fn passfile_password(contents: &str, fields: [&str; 4]) -> Option<String> {
    for line in contents
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
    {
        let mut parts = vec![String::new()];
        let mut chars = line.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                ':' => parts.push(String::new()),
                '\\' if matches!(chars.peek(), Some(':' | '\\')) => {
                    parts.last_mut().unwrap().push(chars.next().unwrap());
                }
                _ => parts.last_mut().unwrap().push(ch),
            }
        }
        if parts.len() == 5
            && parts[..4]
                .iter()
                .zip(fields)
                .all(|(a, b)| a == "*" || a == b)
        {
            return parts.pop();
        }
    }
    None
}

fn default_host() -> &'static str {
    if cfg!(unix) {
        for path in ["/var/run/postgresql", "/private/tmp", "/tmp"] {
            if Path::new(path).exists() {
                return path;
            }
        }
    }
    "localhost"
}

fn defaults(home: Option<&Path>) -> Settings {
    let mut settings = Settings::new();
    put(&mut settings, "host", default_host());
    put(&mut settings, "sslmode", "prefer");
    if let Some(home) = home {
        let (passfile, servicefile, cert_dir) = if cfg!(windows) {
            (
                "PostgreSQL/pgpass.conf",
                "PostgreSQL/.pg_service.conf",
                "PostgreSQL",
            )
        } else {
            (".pgpass", ".pg_service.conf", ".postgresql")
        };
        for (name, path) in [("passfile", passfile), ("servicefile", servicefile)] {
            put(&mut settings, name, home.join(path).to_string_lossy());
        }
        let cert = home.join(cert_dir).join("postgresql.crt");
        let key = home.join(cert_dir).join("postgresql.key");
        if cert.is_file() && key.is_file() {
            put(&mut settings, "sslcert", cert.to_string_lossy());
            put(&mut settings, "sslkey", key.to_string_lossy());
        }
        let root = home.join(cert_dir).join("root.crt");
        if root.is_file() {
            put(&mut settings, "sslrootcert", root.to_string_lossy());
        }
    }
    settings
}

fn options(uri: &str, mut settings: Settings) -> Result<(Config, Settings), String> {
    let fail = || CONNECT_ERROR.to_owned();
    let (base, query) = uri.split_once('?').unwrap_or((uri, ""));
    if uri.contains('\0')
        || uri.as_bytes().iter().enumerate().any(|(i, b)| {
            *b == b'%'
                && !uri
                    .as_bytes()
                    .get(i + 1..i + 3)
                    .is_some_and(|p| p.iter().all(u8::is_ascii_hexdigit))
        })
    {
        return Err(fail());
    }
    let base_config: Config = base.parse().map_err(stage(CONNECT_ERROR))?;
    let mut explicit = Settings::new();
    if let Some(user) = base_config.get_user().filter(|v| !v.is_empty()) {
        put(&mut explicit, "user", user);
    }
    if let Some(password) = base_config.get_password().filter(|v| !v.is_empty()) {
        put(
            &mut explicit,
            "password",
            std::str::from_utf8(password).map_err(|_| fail())?,
        );
    }
    if let Some(database) = base_config.get_dbname() {
        put(&mut explicit, "dbname", database);
    }
    let hosts = base_config.get_hosts();
    if !hosts.is_empty() {
        let names = hosts
            .iter()
            .map(|host| match host {
                Host::Tcp(name) => name.as_str(),
                #[cfg(unix)]
                Host::Unix(path) => path.to_str().unwrap_or_default(),
            })
            .collect::<Vec<_>>()
            .join(",");
        put(&mut explicit, "host", names);
        let authority = base
            .split_once("://")
            .unwrap_or(("", base))
            .1
            .split('/')
            .next()
            .unwrap_or_default()
            .rsplit('@')
            .next()
            .unwrap_or_default();
        let port_count = authority
            .split(',')
            .filter(|entry| {
                entry
                    .rsplit_once(']')
                    .map_or(*entry, |(_, tail)| tail)
                    .contains(':')
            })
            .count();
        if port_count > 0 || hosts.len() > 1 {
            put(
                &mut explicit,
                "port",
                base_config
                    .get_ports()
                    .iter()
                    .map(u16::to_string)
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
    }
    if !query.is_empty() && query.split('&').any(|p| p.split_once('=').is_none()) {
        return Err(fail());
    }
    for (name, value) in form_urlencoded::parse(query.as_bytes()) {
        if name == "ssl" && value == "true" {
            put(&mut explicit, "sslmode", "require");
        } else if name != "user" || !value.is_empty() {
            put(&mut explicit, &name, value);
        }
    }
    let get = |name| explicit.get(name).or_else(|| settings.get(name));
    if let Some(service) = get("service") {
        let contents = get("servicefile")
            .and_then(|path| std::fs::read_to_string(path).ok())
            .ok_or_else(fail)?;
        settings.extend(service_settings(&contents, service).ok_or_else(fail)?);
    }
    settings.extend(explicit);
    if !settings.contains_key("user")
        && let Ok(user) = whoami::username()
    {
        put(&mut settings, "user", user);
    }
    if settings.values().any(|value| value.contains('\0')) {
        return Err(fail());
    }
    let mut query = form_urlencoded::Serializer::new(String::new());
    let local_options = [
        "host",
        "sslmode",
        "sslrootcert",
        "sslcert",
        "sslkey",
        "sslcertmode",
        "sslsni",
        "passfile",
        "service",
        "servicefile",
        "sslpassword",
    ];
    let driver_options = [
        "application_name",
        "channel_binding",
        "connect_timeout",
        "dbname",
        "hostaddr",
        "keepalives",
        "keepalives_idle",
        "keepalives_interval",
        "keepalives_retries",
        "load_balance_hosts",
        "password",
        "port",
        "sslnegotiation",
        "target_session_attrs",
        "tcp_user_timeout",
        "user",
    ];
    let mut startup = settings.get("options").cloned().unwrap_or_default();
    for (name, value) in &settings {
        if local_options.contains(&name.as_str()) || name == "options" {
            continue;
        }
        if driver_options.contains(&name.as_str()) {
            if name != "dbname" || !value.is_empty() {
                query.append_pair(name, value);
            }
        } else {
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
            {
                return Err(fail());
            }
            // postgres's startup-options parser treats a backslash as an
            // escape for the next byte. Keep the entire value in one argument.
            startup.push_str(" -c ");
            startup.push_str(name);
            startup.push('=');
            for ch in value.chars() {
                if ch.is_ascii_whitespace() || ch == '\\' {
                    startup.push('\\');
                }
                startup.push(ch);
            }
        }
    }
    let mut config: Config = format!("postgresql:///?{}", query.finish().replace('+', "%20"))
        .parse()
        .map_err(stage(CONNECT_ERROR))?;
    if !startup.is_empty() {
        config.options(&startup);
    }
    let hosts = settings["host"].split(',').map(|host| {
        if host.is_empty() {
            default_host()
        } else {
            host
        }
    });
    for host in hosts {
        #[cfg(unix)]
        if host.starts_with('/') {
            config.host_path(host);
            continue;
        }
        config.host(host);
    }
    if config.get_password().is_none_or(|v| v.is_empty())
        && let Some(path) = settings.get("passfile")
        && let Ok(contents) = std::fs::read_to_string(path)
    {
        let host = match config.get_hosts().first() {
            Some(Host::Tcp(host)) => host.as_str(),
            _ => "localhost",
        };
        let port = config
            .get_ports()
            .first()
            .copied()
            .unwrap_or(5432)
            .to_string();
        let fields = [
            host,
            &port,
            config.get_dbname().unwrap_or(""),
            config.get_user().unwrap_or(""),
        ];
        if let Some(password) = passfile_password(&contents, fields) {
            config.password(password);
        }
    }
    Ok((config, settings))
}

pub(super) fn connect(uri: &str) -> Result<Client, String> {
    let home = std::env::var_os(if cfg!(windows) { "APPDATA" } else { "HOME" }).map(PathBuf::from);
    let mut settings = defaults(home.as_deref());
    for &(env, name) in ENV {
        if let Ok(value) = std::env::var(env)
            && (!value.is_empty() || name == "sslcertmode")
        {
            put(&mut settings, name, value);
        }
    }
    let (mut config, settings) = options(uri, settings)?;
    let get = |name| {
        settings
            .get(name)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    };
    let root = get("sslrootcert");
    let mode = if root == Some("system") {
        "verify-full"
    } else {
        get("sslmode").unwrap_or("prefer")
    };
    let client_cert_mode = settings.get("sslcertmode").map_or("allow", String::as_str);
    if !matches!(client_cert_mode, "allow" | "disable") {
        return Err(CONNECT_ERROR.into());
    }
    let direct = get("sslnegotiation") == Some("direct");
    let mode = if direct && mode == "prefer" {
        "require"
    } else {
        mode
    };
    let ssl_mode = match mode {
        "disable" | "allow" => SslMode::Disable,
        "prefer" => SslMode::Prefer,
        "require" | "verify-ca" | "verify-full" => SslMode::Require,
        _ => return Err(CONNECT_ERROR.into()),
    };
    config.ssl_mode(ssl_mode);
    let mut tls = native_tls::TlsConnector::builder();
    if mode != "disable"
        && config
            .get_hosts()
            .iter()
            .any(|host| matches!(host, Host::Tcp(_)))
    {
        if let Some(path) = root.filter(|path| *path != "system") {
            let pem = std::fs::read_to_string(path).map_err(|_| CONNECT_ERROR)?;
            tls.disable_built_in_roots(true);
            let mut found = false;
            for section in pem.split_inclusive("-----END CERTIFICATE-----") {
                if let Some(start) = section.find("-----BEGIN CERTIFICATE-----") {
                    let cert = native_tls::Certificate::from_pem(&section.as_bytes()[start..])
                        .map_err(|_| CONNECT_ERROR)?;
                    tls.add_root_certificate(cert);
                    found = true;
                }
            }
            if !found {
                return Err(CONNECT_ERROR.into());
            }
        }
        if matches!(mode, "allow" | "prefer") || mode == "require" && root.is_none() {
            tls.danger_accept_invalid_certs(true);
            tls.danger_accept_invalid_hostnames(true);
        } else if mode == "verify-ca" || mode == "require" && root.is_some() {
            tls.danger_accept_invalid_hostnames(true);
        }
        if get("sslsni") == Some("0") {
            tls.use_sni(false);
        }
        if direct {
            tls.request_alpns(&["postgresql"]);
        }
        if client_cert_mode != "disable" {
            match (get("sslcert"), get("sslkey")) {
                (Some(cert), Some(key)) => {
                    let cert = std::fs::read(cert).map_err(|_| CONNECT_ERROR)?;
                    let key = std::fs::read(key).map_err(|_| CONNECT_ERROR)?;
                    tls.identity(
                        native_tls::Identity::from_pkcs8(&cert, &key).map_err(|_| CONNECT_ERROR)?,
                    );
                }
                (None, None) => {}
                _ => return Err(CONNECT_ERROR.into()),
            }
        }
    }
    let tls = MakeTlsConnector::new(tls.build().map_err(|_| CONNECT_ERROR)?);
    match config.connect(tls.clone()) {
        Err(err)
            if mode == "allow"
                && !err
                    .code()
                    .is_some_and(|code| matches!(code.code(), "28P01" | "3D000")) =>
        {
            config
                .ssl_mode(SslMode::Require)
                .connect(tls)
                .map_err(stage(CONNECT_ERROR))
        }
        result => result.map_err(stage(CONNECT_ERROR)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_service_before_uri_overrides_and_uses_matching_passfile_entry() {
        let files = tempfile::tempdir().unwrap();
        let service = files.path().join("pg_service.conf");
        let passfile = files.path().join("pgpass");
        std::fs::write(&service, "[other]\nuser=ignored\n[bench]\nuser=service_user\nhost=service.test\nport=5438\ndbname=service_db\n[after]\nuser=ignored\n").unwrap();
        std::fs::write(
            &passfile,
            "# comment\nservice.test:5438:override_db:service_user:a\\:b\\\\c\n*:*:*:*:fallback\n",
        )
        .unwrap();
        let mut settings = defaults(None);
        put(&mut settings, "user", "environment_user");
        put(&mut settings, "host", "environment.test");
        put(&mut settings, "port", "5437");
        put(&mut settings, "servicefile", service.to_str().unwrap());
        put(&mut settings, "passfile", passfile.to_str().unwrap());
        let (config, _) = options("postgresql:///override_db?service=bench", settings).unwrap();
        assert_eq!(config.get_user(), Some("service_user"));
        assert_eq!(config.get_hosts(), &[Host::Tcp("service.test".into())]);
        assert_eq!(config.get_ports(), &[5438]);
        assert_eq!(config.get_dbname(), Some("override_db"));
        assert_eq!(config.get_password(), Some(b"a:b\\c".as_slice()));
    }

    #[test]
    fn explicit_credentials_and_host_override_defaults() {
        let mut settings = defaults(None);
        put(&mut settings, "sslmode", "disable");
        let (config, options) = options(
            "postgresql://test:p%3Aa@old/db?host=primary,replica&port=5437,5438&application_name=a%2Bb&%73slmode=verify-full",
            settings,
        ).unwrap();
        assert_eq!(
            config.get_hosts(),
            &[Host::Tcp("primary".into()), Host::Tcp("replica".into())]
        );
        assert_eq!(config.get_ports(), &[5437, 5438]);
        assert_eq!(config.get_password(), Some(b"p:a".as_slice()));
        assert_eq!(config.get_application_name(), Some("a+b"));
        assert_eq!(options.get("sslmode").unwrap(), "verify-full");
    }

    #[test]
    fn preserves_startup_gucs_and_value_boundaries() {
        let (config, _) = options(
            "postgresql://test@localhost/test?options=-c%20jit%3Doff&search_path=one%2C%20%22with%20space%22",
            defaults(None),
        ).unwrap();
        assert_eq!(
            config.get_options(),
            Some(r#"-c jit=off -c search_path=one,\ "with\ space""#)
        );
    }

    #[test]
    fn connection_input_errors_do_not_expose_credentials() {
        for uri in [
            "postgresql://user:secret%00@localhost/",
            "postgresql://user:secret@localhost/?bad",
            "postgresql://user:secret@localhost/?port=%invalid",
        ] {
            let err = options(uri, defaults(None)).err().unwrap();
            assert_eq!(err, CONNECT_ERROR);
        }
    }
}
