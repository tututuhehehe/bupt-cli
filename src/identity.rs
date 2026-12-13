use crate::cli::{CliError, CliResult, Context, Outcome};
use clap::{Arg, ArgAction, ArgMatches, Command};
use cookie_store::CookieExpiration;
use serde_json::{Map, Value, json};
use std::fmt;
use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const SESSION_FILENAME: &str = "session.json";
const CREDENTIALS_FILENAME: &str = "credentials.json";
const CACHE_VERSION: u64 = 2;
const UCLOUD_EXPIRY_BUFFER_SECONDS: f64 = 60.0;
const SAFE_MOBILE_DIAGNOSTIC: &str = "cached mobile JWGL login failed; details suppressed";
const PUBLIC_USER_FIELDS: &[&str] = &["user_id", "user_name", "real_name"];
const CAS_SERVICE_URL: &str =
    "https://auth.bupt.edu.cn/authserver/login?service=https%3A%2F%2Fucloud.bupt.edu.cn%2Fuclass";

// The protocol and native store are production code with an injected transport.
// The CLI keeps `Offline` until the parent wires the bounded transport.
mod cas;
// `diagnose` uses the injected transport; the parent lane still owns the CLI
// transport factory and the final command wiring.
mod mobile;
mod probe;
mod session;

pub(crate) use cas::CasService;
pub(crate) use session::{
    CasCookie, OwnedCasSession, load_cas_cookies_for_auth, load_owned_cas_session,
};

const DIAGNOSE_GROUPS: &[&str] = &[
    "public",
    "cas",
    "electricity",
    "portal",
    "ucloud",
    "mobile_jwgl",
    "jwgl_dom",
    "other",
];

pub(crate) fn commands() -> Vec<Command> {
    vec![
        Command::new("login")
            .about("Register and verify a campus account")
            .arg(
                Arg::new("user")
                    .long("user")
                    .value_name("ID")
                    .help("Student id"),
            )
            .arg(
                Arg::new("password")
                    .long("password")
                    .value_name("PASSWORD")
                    .help("Campus password (visible in shell history)"),
            )
            .arg(
                Arg::new("role")
                    .long("role")
                    .value_name("ROLE")
                    .help("Explicit academic role: graduate or undergraduate"),
            )
            .arg(
                Arg::new("force")
                    .long("force")
                    .action(ArgAction::SetTrue)
                    .help("Ignore the cached session"),
            ),
        Command::new("status").about("Show local account and session state"),
        Command::new("logout").about("Forget saved credentials and sessions"),
        Command::new("diagnose")
            .about("Check service availability")
            .arg(
                Arg::new("only")
                    .long("only")
                    .value_name("GROUPS")
                    .help("Comma-separated groups to check"),
            )
            .arg(
                Arg::new("request_timeout")
                    .long("request-timeout")
                    .value_name("SECONDS")
                    .value_parser(positive_timeout)
                    .help("Per-request timeout in seconds"),
            ),
    ]
}

fn positive_timeout(text: &str) -> Result<f64, String> {
    let value = text
        .parse::<f64>()
        .map_err(|_| "expected seconds as a number")?;
    if !value.is_finite() || value <= 0.0 {
        return Err("expected a finite positive timeout".into());
    }
    Ok(value)
}

pub(crate) fn run(
    name: &str,
    matches: &ArgMatches,
    context: &mut Context<'_>,
) -> CliResult<Outcome> {
    match name {
        "login" => run_login(matches, context),
        "status" => run_status(context),
        "logout" => run_logout(context),
        "diagnose" => probe::run(matches, context),
        _ => Err(CliError::usage(format!("unknown identity command: {name}"))),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Role {
    Graduate,
    Undergraduate,
}

impl Role {
    fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "graduate" | "研究生" | "硕士" | "博士" | "grad" | "postgrad" => {
                Some(Self::Graduate)
            }
            "undergraduate" | "本科生" | "本科" | "undergrad" | "ug" => {
                Some(Self::Undergraduate)
            }
            _ => None,
        }
    }
}

/// Read-only local profile metadata; it contains no password, session cookie or
/// token material. The per-login revision is private and never formatted.
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct LocalProfile {
    username: String,
    role: Option<Role>,
    has_password: bool,
    session_revision: Option<String>,
}

impl fmt::Debug for LocalProfile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalProfile")
            .field("username", &self.username)
            .field("role", &self.role)
            .field("has_password", &self.has_password)
            .finish_non_exhaustive()
    }
}

impl LocalProfile {
    pub(crate) fn username(&self) -> &str {
        &self.username
    }

    pub(crate) fn role(&self) -> Option<Role> {
        self.role
    }

    pub(crate) fn has_password(&self) -> bool {
        self.has_password
    }

    fn session_revision(&self) -> Option<&str> {
        self.session_revision.as_deref()
    }
}

struct LoginRequest {
    username: String,
    password: String,
    role: Role,
}

impl fmt::Debug for LoginRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LoginRequest")
            .field("username", &self.username)
            .field("role", &self.role)
            .field("password", &"<redacted>")
            .finish()
    }
}

fn run_login(matches: &ArgMatches, context: &mut Context<'_>) -> CliResult<Outcome> {
    let request = login_arguments(matches)?;
    session::login(context, &request)
}

fn login_arguments(matches: &ArgMatches) -> CliResult<LoginRequest> {
    use std::io::{IsTerminal, Write};

    let role = matches
        .get_one::<String>("role")
        .and_then(|value| Role::parse(value))
        .ok_or_else(|| CliError::usage("login requires --role graduate or --role undergraduate"))?;
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    let username = match matches.get_one::<String>("user") {
        Some(value) => value.trim().to_owned(),
        None if interactive => {
            std::io::stderr()
                .write_all("学号: ".as_bytes())
                .map_err(|_| CliError::usage("cannot display the login prompt"))?;
            let mut name = String::new();
            stdin
                .read_line(&mut name)
                .map_err(|_| CliError::usage("cannot read the academic ID"))?;
            name.trim().to_owned()
        }
        None => String::new(),
    };
    if username.is_empty() {
        return Err(CliError::usage("login requires --user"));
    }
    let password = match matches.get_one::<String>("password") {
        Some(value) => value.to_owned(),
        None if interactive => rpassword::prompt_password("密码（不回显）: ")
            .map_err(|_| CliError::usage("cannot read a password from the terminal"))?,
        None => String::new(),
    };
    if password.is_empty() {
        return Err(CliError::usage(
            "login requires --password in non-interactive mode",
        ));
    }
    Ok(LoginRequest {
        username,
        password,
        role,
    })
}

fn run_status(context: &mut Context<'_>) -> CliResult<Outcome> {
    let account = load_profile(&context.config_dir)?;
    let session = load_session(&context.cache_dir, account.as_ref());
    Ok(Outcome {
        data: status_document(context, account.as_ref(), &session),
        code: 0,
        diagnostic: None,
    })
}

fn load_account(config_dir: &Path) -> CliResult<Option<LocalProfile>> {
    let path = config_dir.join(CREDENTIALS_FILENAME);
    let config = match fs::read(&path) {
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes).map_err(|_| {
                CliError::new(
                    3,
                    "auth",
                    "cannot parse the local credentials file",
                    "Fix credentials.json and run `bupt login` again.",
                )
            })?;
            match value {
                Value::Object(object) => object,
                _ => {
                    return Err(CliError::new(
                        3,
                        "auth",
                        "the local credentials file must contain a JSON object",
                        "Fix credentials.json and run `bupt login` again.",
                    ));
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(_) => {
            return Err(CliError::new(
                3,
                "auth",
                "cannot read the local credentials file",
                "Check credentials.json permissions/content, then run `bupt login` again.",
            ));
        }
    };

    let username = config
        .get("username")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let Some(username) = username else {
        return Ok(None);
    };

    let role = config
        .get("role")
        .and_then(Value::as_str)
        .and_then(Role::parse);
    let has_password = config
        .get("password")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty());
    let session_revision = config
        .get("session_revision")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    Ok(Some(LocalProfile {
        username: username.to_owned(),
        role,
        has_password,
        session_revision,
    }))
}

/// Load local profile metadata without reading the session cache or writing state.
///
/// `credentials.json` is the sole source for the username, password presence and
/// role. Account environment variables are intentionally ignored.
pub(crate) fn load_profile(config_dir: &Path) -> CliResult<Option<LocalProfile>> {
    load_account(config_dir)
}

/// Which source `classrooms` may use for the local credentials state.
///
/// Only a confirmed-missing credentials file routes to the anonymous public
/// source. A file that exists but is unreadable, malformed, a symlink or a
/// non-regular file, or lacks a username/password is an auth error here;
/// `load_profile` alone cannot distinguish missing-file from missing-username
/// (both yield `None`), so the file's existence is checked explicitly first.
/// A complete registration with a missing or unknown role is a usage error:
/// the identity is never guessed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClassroomsIdentity {
    Undergraduate,
    Graduate,
    Anonymous,
}

pub(crate) fn classrooms_identity(config_dir: &Path) -> CliResult<ClassroomsIdentity> {
    let path = config_dir.join(CREDENTIALS_FILENAME);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // A missing file under a dangling config-directory link (or
            // any dangling/non-directory ancestor) only *looks* missing;
            // it is an abnormal link, never proof of an anonymous caller.
            reject_dangling_config_ancestors(config_dir)?;
            return Ok(ClassroomsIdentity::Anonymous);
        }
        Err(_) => {
            return Err(CliError::new(
                3,
                "auth",
                "cannot read the local credentials file",
                "Check credentials.json permissions/content, then run `bupt login` again.",
            ));
        }
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                return Err(CliError::new(
                    3,
                    "auth",
                    "cannot read the local credentials file",
                    "Remove the symlink or non-regular file manually, then run `bupt login` again.",
                ));
            }
        }
    }
    let profile = match load_profile(config_dir)? {
        Some(profile) => profile,
        None => {
            return Err(CliError::new(
                3,
                "auth",
                "BUPT credentials are not configured",
                "Run `bupt login` to save credentials.json.",
            ));
        }
    };
    if !profile.has_password() {
        return Err(CliError::new(
            3,
            "auth",
            "BUPT credentials are not configured",
            "Run `bupt login` to save credentials.json.",
        ));
    }
    match profile.role() {
        Some(Role::Undergraduate) => Ok(ClassroomsIdentity::Undergraduate),
        Some(Role::Graduate) => Ok(ClassroomsIdentity::Graduate),
        None => Err(CliError::new(
            2,
            "usage",
            "账号身份未登记或不受支持",
            "运行 `bupt login --role graduate` 或 `--role undergraduate` 重新登记身份。",
        )),
    }
}

/// Refuse (auth 3) when the config directory or any ancestor is a dangling
/// symlink or a non-directory. Plain missing components are fine: they are
/// what a confirmed-missing credentials file looks like.
fn reject_dangling_config_ancestors(config_dir: &Path) -> CliResult<()> {
    let auth_error = || {
        CliError::new(
            3,
            "auth",
            "cannot read the local credentials file",
            "Check credentials.json permissions/content, then run `bupt login` again.",
        )
    };
    for ancestor in config_dir.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if metadata.file_type().is_symlink() => match fs::metadata(ancestor) {
                Ok(target) if target.is_dir() => {}
                _ => return Err(auth_error()),
            },
            Ok(metadata) if !metadata.is_dir() => return Err(auth_error()),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(auth_error()),
        }
    }
    Ok(())
}

/// Load a profile that can open an authenticated command.
///
/// This only requires a username and a nonempty saved password. Role remains
/// operation-specific and is deliberately not validated here.
pub(crate) fn require_authenticated_profile(config_dir: &Path) -> CliResult<LocalProfile> {
    match load_profile(config_dir)? {
        Some(profile) if profile.has_password() => Ok(profile),
        _ => Err(CliError::new(
            3,
            "auth",
            "BUPT credentials are not configured",
            "Run `bupt login` to save credentials.json.",
        )),
    }
}

/// Return `(access_token, user_id)` for a verified native session.
///
/// This never submits the account password and never falls back to a password
/// login. A fresh cached UCloud token is reused; otherwise the persisted CAS
/// cookies are used lazily for exactly one service-ticket/token exchange.
pub(crate) fn require_ucloud_session(context: &mut Context<'_>) -> CliResult<(String, String)> {
    session::require_ucloud_session(context)
}

/// Return an undergraduate mobile-JWGL token, reusing a bound unexpired token
/// before making the one allowed lazy login request.
///
/// This is crate-internal because only the academics service consumes it. The
/// token is persisted atomically in the existing native session; no password or
/// token is returned in any error or output object.
pub(crate) fn require_mobile_jwgl_token(context: &mut Context<'_>) -> CliResult<String> {
    session::require_mobile_jwgl_token(context)
}

#[derive(Debug)]
struct SessionSnapshot {
    data: Map<String, Value>,
    accepted: bool,
    mismatch: bool,
    error: String,
}

impl SessionSnapshot {
    fn empty(error: impl Into<String>) -> Self {
        Self {
            data: Map::new(),
            accepted: false,
            mismatch: false,
            error: error.into(),
        }
    }
}

fn load_session(cache_dir: &Path, account: Option<&LocalProfile>) -> SessionSnapshot {
    let path = cache_dir.join(SESSION_FILENAME);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return SessionSnapshot::empty("");
        }
        Err(_) => return SessionSnapshot::empty("cannot read the session cache"),
    };
    let value: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return SessionSnapshot::empty("cannot parse the session cache"),
    };
    let Value::Object(mut data) = value else {
        return SessionSnapshot::empty("the session cache must contain a JSON object");
    };

    let Some(account) = account else {
        return SessionSnapshot::empty("no configured account; session cache not adopted");
    };
    if !account.has_password() {
        return SessionSnapshot::empty(
            "the saved profile has no password; session cache not adopted",
        );
    }
    let Some(session_username) = data
        .get("username")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return SessionSnapshot::empty("the session cache has no account owner");
    };
    if session_username != account.username() {
        let mut snapshot =
            SessionSnapshot::empty("the session cache belongs to a different account");
        snapshot.mismatch = true;
        return snapshot;
    }

    let session_revision = data
        .get("session_revision")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if session_revision != account.session_revision() {
        return SessionSnapshot::empty(
            "the session cache is not bound to the current credential revision",
        );
    }

    let version = data.get("version").and_then(Value::as_u64);
    match version {
        Some(1) => {
            // Legacy caches have no verified role. CAS/UCloud state is
            // role-independent; mobile JWGL state is not.
            data.remove("mobile_jwgl");
            SessionSnapshot {
                data,
                accepted: true,
                mismatch: false,
                error: String::new(),
            }
        }
        Some(CACHE_VERSION) => {
            let session_role = data
                .get("role")
                .and_then(Value::as_str)
                .and_then(Role::parse);
            match (account.role(), session_role) {
                (Some(expected), Some(actual)) if expected == actual => SessionSnapshot {
                    data,
                    accepted: true,
                    mismatch: false,
                    error: String::new(),
                },
                _ => SessionSnapshot::empty("the session cache role does not match this account"),
            }
        }
        _ => SessionSnapshot::empty("unsupported session cache version"),
    }
}

fn status_document(
    context: &Context<'_>,
    account: Option<&LocalProfile>,
    session: &SessionSnapshot,
) -> Value {
    let now = unix_now();
    let session_path = context.cache_dir.join(SESSION_FILENAME);
    let empty = Map::new();
    let data = if session.accepted {
        &session.data
    } else {
        &empty
    };

    let username = if session.accepted {
        data.get("username")
            .and_then(Value::as_str)
            .map(|value| json!(value))
    } else {
        account
            .map(|account| json!(account.username()))
            .or(Some(Value::Null))
    }
    .unwrap_or(Value::Null);
    let user = public_user(data.get("user"));
    let cookies = cookie_status(data.get("cookies"), now);
    let ucloud = ucloud_status(data.get("ucloud"), now);
    let mobile_data =
        if session.accepted && account.and_then(|account| account.role()) != Some(Role::Graduate) {
            data.get("mobile_jwgl")
        } else {
            None
        };
    let mobile = mobile_status(mobile_data, now);
    let ucloud_present = ucloud["present"].as_bool().unwrap_or(false);
    let ucloud_expired = ucloud["expired"].as_bool().unwrap_or(false);
    let cas_logins_total = if session.accepted {
        data.get("cas_logins_total")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    } else {
        0
    };

    json!({
        "exists": session.accepted,
        "path": path_string(&session_path),
        "username": username,
        "user": user,
        "created_at": string_or_null(data.get("created_at")),
        "updated_at": string_or_null(data.get("updated_at")),
        "cache_error": session.error,
        "cache_username_mismatch": session.mismatch,
        "cookie_count": cookies.total,
        "cookies_expire_at": cookies.earliest_expiry.and_then(iso_epoch).map(Value::String).unwrap_or(Value::Null),
        "ucloud": ucloud,
        "mobile_jwgl": mobile,
        "cas_logins_total": cas_logins_total,
        "locally_valid": session.accepted
            && cookies.usable > 0
            && ucloud_present
            && !ucloud_expired,
        "note": "locally_valid is only a local estimate from cached expiries and does not prove a service will accept the session; run the specific command to check that service, and use `bupt diagnose` only for troubleshooting availability",
    })
}

#[derive(Debug, Default)]
struct CookieStatus {
    total: u64,
    usable: u64,
    earliest_expiry: Option<f64>,
}

fn cookie_status(cookies: Option<&Value>, now: f64) -> CookieStatus {
    let Some(cookies) = cookies.and_then(Value::as_array) else {
        return CookieStatus::default();
    };
    // Native sessions use the maintained cookie-store serialization. Older
    // caches (and the public contract fixtures) use the flat v1/v2 shape; keep
    // that read-only view so `status` does not regress for existing state.
    if let Some(mut status) = maintained_cookie_status(cookies, now) {
        status.total = cookies.len() as u64;
        return status;
    }
    let native_shape = cookies
        .iter()
        .any(|cookie| cookie.get("raw_cookie").is_some());
    if native_shape {
        return CookieStatus {
            total: cookies.len() as u64,
            ..CookieStatus::default()
        };
    }
    legacy_cookie_status(cookies, now)
}

fn maintained_cookie_status(cookies: &[Value], now: f64) -> Option<CookieStatus> {
    let bytes = serde_json::to_vec(cookies).ok()?;
    let store = cookie_store::serde::json::load_all(Cursor::new(bytes)).ok()?;
    let mut status = CookieStatus {
        total: cookies.len() as u64,
        ..CookieStatus::default()
    };
    for cookie in store.iter_any() {
        let expiry = match &cookie.expires {
            CookieExpiration::AtUtc(value) => Some(value.unix_timestamp() as f64),
            CookieExpiration::SessionEnd => None,
        };
        if let Some(expiry) = expiry {
            status.earliest_expiry = Some(
                status
                    .earliest_expiry
                    .map_or(expiry, |current| current.min(expiry)),
            );
        }
        let domained = cookie
            .domain
            .as_cow()
            .is_some_and(|value| !value.is_empty());
        let named = !cookie.name().is_empty();
        let valued = !cookie.value().is_empty();
        let expired = expiry.is_some_and(|value| value <= now);
        if domained && named && valued && !expired {
            status.usable += 1;
        }
    }
    Some(status)
}

fn legacy_cookie_status(cookies: &[Value], now: f64) -> CookieStatus {
    let mut status = CookieStatus {
        total: cookies.len() as u64,
        ..CookieStatus::default()
    };
    for cookie in cookies {
        let Some(cookie) = cookie.as_object() else {
            continue;
        };
        let expiry = cookie
            .get("expires")
            .and_then(number_value)
            .filter(|value| value.is_finite());
        if let Some(expiry) = expiry {
            status.earliest_expiry = Some(
                status
                    .earliest_expiry
                    .map_or(expiry, |current| current.min(expiry)),
            );
        }
        let domained = cookie
            .get("domain")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty());
        let named = cookie
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty());
        let valued = cookie
            .get("value")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty());
        let expired = expiry.is_some_and(|value| value <= now);
        if domained && named && valued && !expired {
            status.usable += 1;
        }
    }
    status
}

fn public_user(user: Option<&Value>) -> Value {
    let mut public = Map::new();
    let Some(user) = user.and_then(Value::as_object) else {
        return Value::Object(public);
    };
    for field in PUBLIC_USER_FIELDS {
        let Some(value) = user.get(*field) else {
            continue;
        };
        let scalar = if *field == "user_id" {
            if let Some(value) = value.as_str() {
                Some(Value::String(value.to_owned()))
            } else if let Some(value) = value.as_i64() {
                Some(Value::from(value))
            } else {
                value.as_u64().map(Value::from)
            }
        } else {
            value.as_str().map(|value| Value::String(value.to_owned()))
        };
        if let Some(scalar) = scalar {
            public.insert((*field).to_owned(), scalar);
        }
    }
    Value::Object(public)
}

fn ucloud_status(ucloud: Option<&Value>, now: f64) -> Value {
    let Some(ucloud) = ucloud.and_then(Value::as_object) else {
        return empty_ucloud();
    };
    let Some(token) = ucloud
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    else {
        return empty_ucloud();
    };
    let explicit_expiry = ucloud.get("expires_at").and_then(number_value);
    let expiry = explicit_expiry.or_else(|| jwt_expiry(token));
    let expired = expiry.map(|value| value <= now + UCLOUD_EXPIRY_BUFFER_SECONDS);
    json!({
        "present": true,
        "expired": expired.unwrap_or(false),
        "expires_at": explicit_expiry.and_then(iso_epoch).map(Value::String).unwrap_or(Value::Null),
        "user_id": string_or_null(ucloud.get("user_id")),
        "user_name": string_or_null(ucloud.get("user_name")),
    })
}

fn empty_ucloud() -> Value {
    json!({
        "present": false,
        "expired": Value::Null,
        "expires_at": Value::Null,
        "user_id": Value::Null,
        "user_name": Value::Null,
    })
}

fn mobile_status(mobile: Option<&Value>, now: f64) -> Value {
    let Some(mobile) = mobile.and_then(Value::as_object) else {
        return empty_mobile();
    };
    let token = mobile
        .get("token")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let expiry = mobile.get("expires_at").and_then(number_value);
    let last_error = mobile
        .get("last_error")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(|_| json!(SAFE_MOBILE_DIAGNOSTIC))
        .unwrap_or(Value::Null);
    json!({
        "present": token.is_some(),
        "expired": token.map(|_| expiry.is_some_and(|value| value <= now)),
        "expires_at": expiry.and_then(iso_epoch).map(Value::String).unwrap_or(Value::Null),
        "last_error": last_error,
        "blocked_until": mobile
            .get("blocked_until")
            .and_then(number_value)
            .and_then(iso_epoch)
            .map(Value::String)
            .unwrap_or(Value::Null),
    })
}

fn empty_mobile() -> Value {
    json!({
        "present": false,
        "expired": Value::Null,
        "expires_at": Value::Null,
        "last_error": Value::Null,
        "blocked_until": Value::Null,
    })
}

fn string_or_null(value: Option<&Value>) -> Value {
    value
        .and_then(Value::as_str)
        .map(|value| json!(value))
        .unwrap_or(Value::Null)
}

fn number_value(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
}

fn run_logout(context: &mut Context<'_>) -> CliResult<Outcome> {
    let session_path = context.cache_dir.join(SESSION_FILENAME);
    let credentials_path = context.config_dir.join(CREDENTIALS_FILENAME);
    ensure_removable(&session_path, "session cache")?;
    ensure_removable(&credentials_path, "credentials file")?;

    let removed = remove_owned_file(&session_path, "session cache")?;
    remove_owned_file(&credentials_path, "credentials file")?;
    Ok(Outcome {
        data: json!({"removed": removed, "path": path_string(&session_path)}),
        code: 0,
        diagnostic: None,
    })
}

fn ensure_removable(path: &Path, label: &str) -> CliResult<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => {
            return Err(CliError::new(
                3,
                "auth",
                format!("cannot inspect the local {label}"),
                "Check the file permissions.",
            ));
        }
    };
    if metadata.file_type().is_symlink() {
        return Err(CliError::new(
            3,
            "auth",
            format!("refusing to remove a symlink at the local {label} path"),
            "Remove the symlink manually, then run `bupt logout` again.",
        ));
    }
    if !metadata.file_type().is_file() {
        return Err(CliError::new(
            3,
            "auth",
            format!("refusing to remove a non-regular local {label}"),
            "Remove it manually, then run `bupt logout` again.",
        ));
    }
    Ok(())
}

fn remove_owned_file(path: &Path, label: &str) -> CliResult<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(CliError::new(
            3,
            "auth",
            format!("cannot delete the local {label}"),
            "Check the file permissions.",
        )),
    }
}

fn requested_groups(matches: &ArgMatches) -> CliResult<Vec<String>> {
    let Some(raw) = matches.get_one::<String>("only") else {
        return Ok(DIAGNOSE_GROUPS
            .iter()
            .map(|group| (*group).to_owned())
            .collect());
    };
    let mut groups = Vec::new();
    for part in raw.split(',') {
        let group = part.trim();
        if group.is_empty() {
            continue;
        }
        if !DIAGNOSE_GROUPS.contains(&group) {
            return Err(CliError::usage(format!(
                "unknown diagnose group: {group}; available: {}",
                DIAGNOSE_GROUPS.join(", ")
            )));
        }
        if !groups.iter().any(|existing| existing == group) {
            groups.push(group.to_owned());
        }
    }
    if groups.is_empty() {
        Ok(DIAGNOSE_GROUPS
            .iter()
            .map(|group| (*group).to_owned())
            .collect())
    } else {
        Ok(groups)
    }
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn iso_epoch(epoch: f64) -> Option<String> {
    if !epoch.is_finite() {
        return None;
    }
    let seconds = epoch.floor() as i64;
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = day_seconds / 3_600;
    let minute = (day_seconds % 3_600) / 60;
    let second = day_seconds % 60;
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

fn jwt_payload(token: &str) -> Option<Map<String, Value>> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64url_decode(payload)?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value.as_object().cloned()
}

fn jwt_expiry(token: &str) -> Option<f64> {
    jwt_payload(token)?.get("exp").and_then(number_value)
}

fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    let mut output = Vec::new();
    let mut buffer = 0_u32;
    let mut bits = 0_u32;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    const PROFILE_PASSWORD: &str = "TEST-ONLY-PROFILE-PASSWORD-4a7c";
    const PROFILE_COOKIE: &str = "TEST-ONLY-PROFILE-COOKIE-b8d2";
    const PROFILE_TOKEN: &str = "TEST-ONLY-PROFILE-TOKEN-c9e3";
    const PROFILE_REVISION: &str = "TEST-ONLY-PROFILE-REVISION-d1e4";
    const LOGIN_USER: &str = "2026000001";
    const LOGIN_PASSWORD: &str = "TEST-ONLY-LOGIN-PASSWORD-1a2b";

    fn write_profile(directory: &Path, value: &Value) {
        let text = serde_json::to_string_pretty(value).expect("serialize profile");
        fs::write(directory.join(CREDENTIALS_FILENAME), text).expect("write profile");
    }

    fn load_isolated_profile(directory: &Path) -> CliResult<Option<LocalProfile>> {
        load_profile(directory)
    }

    #[test]
    fn profile_normalizes_username_role_and_password_presence() {
        let directory = tempdir().expect("create profile directory");
        write_profile(
            directory.path(),
            &serde_json::json!({
                "username": " 2026000001 ",
                "password": PROFILE_PASSWORD,
                "role": "研究生",
                "session_revision": PROFILE_REVISION,
                "cookie": PROFILE_COOKIE,
                "access_token": PROFILE_TOKEN,
                "unrelated": {"nested": "ignored"}
            }),
        );

        let profile = load_isolated_profile(directory.path())
            .expect("load profile")
            .expect("profile is present");
        assert_eq!(profile.username(), "2026000001");
        assert_eq!(profile.role(), Some(Role::Graduate));
        assert!(profile.has_password());
        assert_eq!(profile.session_revision(), Some(PROFILE_REVISION));

        let debug = format!("{profile:?}");
        for secret in [
            PROFILE_PASSWORD,
            PROFILE_COOKIE,
            PROFILE_TOKEN,
            PROFILE_REVISION,
        ] {
            assert!(!debug.contains(secret), "Debug output leaked {secret}");
        }
    }

    #[test]
    fn profile_keeps_passwordless_and_missing_or_invalid_role_explicit() {
        let passwordless_dir = tempdir().expect("create passwordless directory");
        write_profile(
            passwordless_dir.path(),
            &serde_json::json!({"username": " 2026000002 ", "role": "本科生"}),
        );
        let passwordless = load_isolated_profile(passwordless_dir.path())
            .expect("load passwordless profile")
            .expect("passwordless profile is present");
        assert_eq!(passwordless.username(), "2026000002");
        assert_eq!(passwordless.role(), Some(Role::Undergraduate));
        assert!(!passwordless.has_password());

        let missing_role_dir = tempdir().expect("create missing-role directory");
        write_profile(
            missing_role_dir.path(),
            &serde_json::json!({"username": "2026000003", "password": PROFILE_PASSWORD}),
        );
        let missing_role = load_isolated_profile(missing_role_dir.path())
            .expect("load missing-role profile")
            .expect("missing-role profile is present");
        assert_eq!(missing_role.role(), None);
        assert_eq!(missing_role.session_revision(), None);

        let invalid_role_dir = tempdir().expect("create invalid-role directory");
        write_profile(
            invalid_role_dir.path(),
            &serde_json::json!({
                "username": "2026000004",
                "password": PROFILE_PASSWORD,
                "role": "staff"
            }),
        );
        let invalid_role = load_isolated_profile(invalid_role_dir.path())
            .expect("load invalid-role profile")
            .expect("invalid-role profile is present");
        assert_eq!(invalid_role.role(), None);
    }

    #[test]
    fn profile_absent_file_is_none() {
        let directory = tempdir().expect("create empty profile directory");
        assert!(
            load_isolated_profile(directory.path())
                .expect("load profile")
                .is_none()
        );
    }

    #[test]
    fn classrooms_identity_routes_only_on_a_confirmed_missing_file() {
        // No file at all (including a missing config directory) is anonymous.
        let missing_dir = tempdir().expect("create empty profile directory");
        assert_eq!(
            classrooms_identity(missing_dir.path()).expect("missing file"),
            ClassroomsIdentity::Anonymous
        );
        assert_eq!(
            classrooms_identity(&missing_dir.path().join("absent")).expect("missing directory"),
            ClassroomsIdentity::Anonymous
        );

        // Complete registrations route by role without any session lookup.
        for (role, expected) in [
            ("undergraduate", ClassroomsIdentity::Undergraduate),
            ("graduate", ClassroomsIdentity::Graduate),
        ] {
            let directory = tempdir().expect("create profile directory");
            write_profile(
                directory.path(),
                &serde_json::json!({
                    "username": LOGIN_USER,
                    "password": PROFILE_PASSWORD,
                    "role": role,
                }),
            );
            assert_eq!(
                classrooms_identity(directory.path()).expect("complete registration"),
                expected
            );
        }
    }

    #[test]
    fn classrooms_identity_rejects_broken_files_as_auth_and_unknown_roles_as_usage() {
        let auth_cases: Vec<Value> = vec![
            serde_json::json!({}),
            serde_json::json!({"username": LOGIN_USER, "role": "graduate"}),
            serde_json::json!({"password": PROFILE_PASSWORD, "role": "graduate"}),
            serde_json::json!({"username": "  ", "password": PROFILE_PASSWORD, "role": "graduate"}),
            serde_json::json!({"username": LOGIN_USER, "password": "", "role": "graduate"}),
        ];
        for value in auth_cases {
            let directory = tempdir().expect("create profile directory");
            write_profile(directory.path(), &value);
            let error = classrooms_identity(directory.path())
                .expect_err("incomplete file must not become anonymous");
            assert_eq!((error.code, error.kind), (3, "auth"), "{value}");
        }

        // Malformed JSON and a non-object document stay auth errors.
        for bytes in [b"{not json".as_slice(), b"[]".as_slice()] {
            let directory = tempdir().expect("create profile directory");
            fs::write(directory.path().join(CREDENTIALS_FILENAME), bytes)
                .expect("write malformed profile");
            let error =
                classrooms_identity(directory.path()).expect_err("malformed file must be auth");
            assert_eq!((error.code, error.kind), (3, "auth"));
        }

        // A directory at the credentials path is not a missing file.
        let directory = tempdir().expect("create profile directory");
        fs::create_dir(directory.path().join(CREDENTIALS_FILENAME))
            .expect("create directory in place of credentials");
        let error = classrooms_identity(directory.path()).expect_err("directory must be auth");
        assert_eq!((error.code, error.kind), (3, "auth"));

        // Complete credentials with a missing or unknown role are usage,
        // never a guess at either source.
        for value in [
            serde_json::json!({"username": LOGIN_USER, "password": PROFILE_PASSWORD}),
            serde_json::json!({"username": LOGIN_USER, "password": PROFILE_PASSWORD, "role": "visitor"}),
        ] {
            let directory = tempdir().expect("create profile directory");
            write_profile(directory.path(), &value);
            let error = classrooms_identity(directory.path()).expect_err("unknown role");
            assert_eq!((error.code, error.kind), (2, "usage"), "{value}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn classrooms_identity_rejects_a_symlink_as_auth() {
        let directory = tempdir().expect("create profile directory");
        let target = directory.path().join("target.json");
        fs::write(
            &target,
            serde_json::to_vec(&serde_json::json!({
                "username": LOGIN_USER,
                "password": PROFILE_PASSWORD,
                "role": "graduate",
            }))
            .expect("serialize target"),
        )
        .expect("write target");
        std::os::unix::fs::symlink(&target, directory.path().join(CREDENTIALS_FILENAME))
            .expect("link credentials");
        let error =
            classrooms_identity(directory.path()).expect_err("a symlink is not a registration");
        assert_eq!((error.code, error.kind), (3, "auth"));
    }

    #[cfg(unix)]
    #[test]
    fn classrooms_identity_never_treats_a_dangling_config_link_as_missing() {
        // The config directory itself is a dangling symlink: looking up
        // `credentials.json` underneath it reports NotFound, but that is an
        // abnormal link, not a confirmed-missing credentials file.
        let directory = tempdir().expect("create profile root");
        let dangling = directory.path().join("config-link");
        std::os::unix::fs::symlink(directory.path().join("missing-target"), &dangling)
            .expect("create dangling config link");
        let error =
            classrooms_identity(&dangling).expect_err("dangling config dir is not anonymous");
        assert_eq!((error.code, error.kind), (3, "auth"));

        // Same when the dangling link is an ancestor of the config dir.
        let nested = dangling.join("config");
        let error = classrooms_identity(&nested).expect_err("dangling ancestor is not anonymous");
        assert_eq!((error.code, error.kind), (3, "auth"));

        // Control: a symlink to an existing directory with no credentials
        // file inside it is still a confirmed-missing file.
        let real = directory.path().join("real-config");
        fs::create_dir(&real).expect("create real config dir");
        let linked = directory.path().join("linked-config");
        std::os::unix::fs::symlink(&real, &linked).expect("create valid config link");
        assert_eq!(
            classrooms_identity(&linked).expect("valid link to an empty dir"),
            ClassroomsIdentity::Anonymous
        );
    }

    #[test]
    fn login_request_debug_redacts_password() {
        let request = LoginRequest {
            username: LOGIN_USER.to_owned(),
            password: LOGIN_PASSWORD.to_owned(),
            role: Role::Graduate,
        };
        let debug = format!("{request:?}");
        assert!(!debug.contains(LOGIN_PASSWORD));
        assert!(debug.contains("<redacted>"));
        assert!(debug.contains(LOGIN_USER));
    }
}
