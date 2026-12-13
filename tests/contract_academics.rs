mod contract_support;

use contract_support::{Invocation, Sandbox};
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const USER: &str = "20260001";
const OTHER_USER: &str = "20260002";
// Synthetic only. Tests must never contain a real campus password.
const PASSWORD: &str = "synthetic-test-password";

// ---------------------------------------------------------------------------
// Time helpers. The cache must look current whenever the suite runs, so the
// fixtures are generated around the local day instead of being pinned to a date
// that will eventually fall outside every teaching week.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Date {
    year: i32,
    month: u32,
    day: u32,
}

impl Date {
    fn from_days(days: i64) -> Self {
        // Howard Hinnant's civil-from-days algorithm.
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = mp + if mp < 10 { 3 } else { -9 };
        Self {
            year: (y + i64::from(month <= 2)) as i32,
            month: month as u32,
            day: day as u32,
        }
    }

    fn days(self) -> i64 {
        let y = i64::from(self.year) - i64::from(self.month <= 2);
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let month = i64::from(self.month);
        let doy =
            (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(self.day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    fn add_days(self, days: i64) -> Self {
        Self::from_days(self.days() + days)
    }

    fn weekday_index(self) -> usize {
        (self.days() + 3).rem_euclid(7) as usize
    }

    fn iso(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    fn ics_date(self) -> String {
        format!("{:04}{:02}{:02}", self.year, self.month, self.day)
    }
}

fn local_today() -> Date {
    let local = time::OffsetDateTime::now_local().expect("the system local offset is available");
    Date {
        year: local.year(),
        month: u32::from(u8::from(local.month())),
        day: u32::from(local.day()),
    }
}

fn monday_of(day: Date) -> Date {
    day.add_days(-(day.weekday_index() as i64))
}

// ---------------------------------------------------------------------------
// Sandbox helpers.
// ---------------------------------------------------------------------------

fn config_path(sandbox: &Sandbox) -> PathBuf {
    sandbox.root().join("config").join("credentials.json")
}

fn cache_path(sandbox: &Sandbox) -> PathBuf {
    sandbox.root().join("cache").join("timetable.json")
}

fn write_credentials(sandbox: &Sandbox, username: &str, role: &str) {
    fs::write(
        config_path(sandbox),
        serde_json::to_vec_pretty(&json!({
            "username": username,
            "password": PASSWORD,
            "role": role,
        }))
        .expect("serialize synthetic credentials"),
    )
    .expect("write synthetic credentials");
}

fn write_cache(sandbox: &Sandbox, entry: &Value) -> (PathBuf, Vec<u8>) {
    let path = cache_path(sandbox);
    let bytes = serde_json::to_vec_pretty(entry).expect("serialize timetable fixture");
    fs::write(&path, &bytes).expect("write timetable fixture");
    (path, bytes)
}

fn network_guarded_command(sandbox: &Sandbox) -> Command {
    let mut command = sandbox.command();
    // Best-effort only: HTTP clients that honor proxy variables fail against a
    // closed local port. This does not cover browser/non-HTTP traffic and does
    // not prove the CLI made no network attempt; injected transport scenarios
    // must assert the call count explicitly.
    for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        command.env(name, "http://127.0.0.1:9");
    }
    for name in ["http_proxy", "https_proxy", "all_proxy"] {
        command.env(name, "http://127.0.0.1:9");
    }
    command.env("NO_PROXY", "").env("no_proxy", "");
    command
}

fn run(sandbox: &Sandbox, args: &[&str]) -> Invocation {
    Invocation(
        network_guarded_command(sandbox)
            .args(args)
            .output()
            .expect("run isolated CLI"),
    )
}

fn run_owned(sandbox: &Sandbox, args: &[String]) -> Invocation {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run(sandbox, &refs)
}

fn error_text(payload: &Value) -> String {
    format!(
        "{} {}",
        payload["error"]["message"].as_str().unwrap_or(""),
        payload["error"]["hint"].as_str().unwrap_or("")
    )
}

fn assert_schema(payload: &Value) {
    assert_eq!(
        payload["schema"],
        json!("bupt.v1"),
        "every business document needs the public schema: {payload}"
    );
}

fn assert_usage(invocation: Invocation) -> Value {
    assert_eq!(
        invocation.code(),
        2,
        "expected usage exit; stdout={:?}; stderr={:?}",
        String::from_utf8_lossy(&invocation.0.stdout),
        String::from_utf8_lossy(&invocation.0.stderr)
    );
    assert!(
        invocation.0.stdout.is_empty(),
        "usage errors must not also print a success document: {:?}",
        String::from_utf8_lossy(&invocation.0.stdout)
    );
    let payload = invocation.stderr_json();
    assert_schema(&payload);
    assert_eq!(payload["ok"], json!(false));
    assert_eq!(payload["error"]["type"], json!("usage"));
    payload
}

fn assert_success(invocation: &Invocation) -> Value {
    assert_eq!(
        invocation.code(),
        0,
        "expected success; stdout={:?}; stderr={:?}",
        String::from_utf8_lossy(&invocation.0.stdout),
        String::from_utf8_lossy(&invocation.0.stderr)
    );
    assert!(
        invocation.0.stderr.is_empty(),
        "success must keep stderr empty: {:?}",
        String::from_utf8_lossy(&invocation.0.stderr)
    );
    let payload = invocation.stdout_json();
    assert_schema(&payload);
    assert_eq!(payload["ok"], json!(true));
    payload
}

fn assert_refresh_required(invocation: Invocation, cache: &Path, before: &[u8], label: &str) {
    assert_ne!(
        invocation.code(),
        0,
        "{label}: an unusable or foreign snapshot must not be served"
    );
    assert!(
        invocation.0.stdout.is_empty(),
        "{label}: refusal must not print timetable data: {:?}",
        String::from_utf8_lossy(&invocation.0.stdout)
    );
    let payload = invocation.stderr_json();
    assert_schema(&payload);
    assert_eq!(payload["ok"], json!(false), "{label}: {payload}");
    assert_eq!(
        payload["error"]["type"],
        json!("auth"),
        "{label}: a missing CAS session is an auth failure"
    );
    let text = error_text(&payload);
    assert!(
        text.contains("会话") && text.contains("login"),
        "{label}: refusal must point at the missing CAS session, got: {text}"
    );
    assert_eq!(
        fs::read(cache).expect("read cache after refusal"),
        before,
        "{label}: a cached query must not rewrite the snapshot"
    );
    assert!(
        !cache.with_extension("json.tmp").exists(),
        "{label}: no temporary timetable file should be left behind"
    );
}

// ---------------------------------------------------------------------------
// Synthetic timetable snapshot. The owner fields (`username` + `role`) are the
// proposed v2 ownership metadata; v1 has `role` but no account and therefore
// cannot be attributed.
// ---------------------------------------------------------------------------

struct Snapshot {
    entry: Value,
    monday: Date,
    class_date: Date,
    second_date: Date,
    last_date: Date,
}

fn synthetic_snapshot(username: &str, role: &str) -> Snapshot {
    let today = local_today();
    let monday = monday_of(today.add_days(-21));
    let mut calendar = Map::new();
    for week in 1..=8 {
        let start = monday.add_days(7 * (week - 1));
        let dates: Vec<Value> = (0..7)
            .map(|offset| json!(start.add_days(offset).iso()))
            .collect();
        calendar.insert(week.to_string(), Value::Array(dates));
    }

    let class_date = monday.add_days(7 + 2); // week 2, Wednesday
    let second_date = monday.add_days(14 + 2); // week 3, Wednesday
    let last_date = monday.add_days(49 + 6); // week 8, Sunday
    let source = if role == "graduate" {
        "yjxt"
    } else {
        "mobile_jwgl"
    };
    let term = if today.month >= 8 {
        format!("{}-{}秋学期", today.year, today.year + 1)
    } else {
        format!("{}-{}春学期", today.year - 1, today.year)
    };

    Snapshot {
        entry: json!({
            "version": 2,
            "role": role,
            "username": username,
            "term": term,
            "source": source,
            "fetched_at": "2026-11-15T00:00:00+00:00",
            "courses": [
                {
                    "name": "光纤通信原理",
                    "weekday_index": 2,
                    "weeks": [2, 3],
                    "period_start": 1,
                    "period_end": 2,
                    "time_start": "08:00",
                    "time_end": "09:35",
                    "teachers": ["测试教师甲"],
                    "rooms": ["3-105"],
                    "campus": "西土城"
                },
                {
                    "name": "合成实验",
                    "weekday_index": 6,
                    "weeks": [8],
                    "period_start": 5,
                    "period_end": 5,
                    "time_start": "11:30",
                    "time_end": "12:15",
                    "teachers": ["测试教师乙"],
                    "rooms": ["实验楼-101"],
                    "campus": "沙河"
                },
                {
                    "name": "今日合成课程",
                    "weekday_index": today.weekday_index(),
                    "weeks": [4],
                    "period_start": 7,
                    "period_end": 7,
                    "time_start": "13:50",
                    "time_end": "14:35",
                    "teachers": ["测试教师丙"],
                    "rooms": ["教三楼-201"],
                    "campus": "西土城"
                }
            ],
            "calendar": calendar,
        }),
        monday,
        class_date,
        second_date,
        last_date,
    }
}

fn snapshot_read_commands(class_date: &str, out: &Path) -> Vec<Vec<String>> {
    vec![
        vec![
            "schedule".to_string(),
            "--date".to_string(),
            class_date.to_string(),
        ],
        vec!["schedule".to_string(), "calendar".to_string()],
        vec![
            "schedule".to_string(),
            "export".to_string(),
            "--out".to_string(),
            out.display().to_string(),
            "--no-open-folder".to_string(),
        ],
    ]
}

fn assert_snapshot_refused(entry: &Value, class_date: Date, label: &str) {
    let sandbox = Sandbox::new();
    write_credentials(&sandbox, USER, "graduate");
    let (cache, before) = write_cache(&sandbox, entry);
    let out = sandbox.root().join(format!("{label}.ics"));

    for args in snapshot_read_commands(&class_date.iso(), &out) {
        let invocation = run_owned(&sandbox, &args);
        assert_refresh_required(invocation, &cache, &before, label);
    }
    assert!(
        !out.exists(),
        "{label}: an export from a foreign snapshot must not create a file"
    );
}

// ---------------------------------------------------------------------------
// Invalid arguments come first: before credentials, cache access or network.
// ---------------------------------------------------------------------------

#[test]
fn invalid_arguments_are_usage_errors_without_credentials_or_cache() {
    let sandbox = Sandbox::new();
    let cases: &[&[&str]] = &[
        &["schedule", "--date", "2026-02-30"],
        &["schedule", "--date", "not-a-date"],
        &["schedule", "--week", "0"],
        &["schedule", "--week", "nope"],
        &["schedule", "export", "--out"],
        &["exams", "unexpected"],
        &["scores", "--semester"],
        &["classrooms", "--campus", "99"],
    ];

    for args in cases {
        let payload = assert_usage(run(&sandbox, args));
        let text = error_text(&payload);
        assert!(
            !text.contains("credentials are not configured"),
            "{args:?}: argument validation ran after credential loading: {text}"
        );
        assert!(
            fs::read_dir(sandbox.root().join("cache"))
                .expect("read cache dir")
                .next()
                .is_none(),
            "{args:?}: invalid arguments created cache state"
        );
    }
}

#[test]
fn invalid_arguments_leave_an_existing_snapshot_untouched() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    let (cache, before) = write_cache(&sandbox, &snapshot.entry);

    let cases: &[&[&str]] = &[
        &["schedule", "--date", "2026-02-30"],
        &["schedule", "--week", "0"],
        &["schedule", "export", "--out"],
        &["classrooms", "--campus", "99"],
    ];
    for args in cases {
        assert_usage(run(&sandbox, args));
        assert_eq!(
            fs::read(&cache).expect("read unchanged cache"),
            before,
            "{args:?}: invalid arguments rewrote the timetable"
        );
    }
}

#[test]
fn removed_schedule_exams_alias_is_a_usage_error_without_side_effects() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    let (cache, before) = write_cache(&sandbox, &snapshot.entry);

    assert_usage(run(&sandbox, &["schedule", "exams"]));
    assert_eq!(fs::read(&cache).expect("read unchanged cache"), before);
}

// ---------------------------------------------------------------------------
// A matching snapshot is read from disk, never refreshed implicitly.
// ---------------------------------------------------------------------------

#[test]
fn cached_schedule_serves_only_the_matching_account_and_role() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    let (cache, before) = write_cache(&sandbox, &snapshot.entry);
    let date = snapshot.class_date.iso();

    let payload = assert_success(&run(&sandbox, &["schedule", "--date", &date]));
    assert_eq!(payload["role"], json!("graduate"));
    assert_eq!(payload["from_cache"], json!(true));
    assert_eq!(payload["range"], json!([date.clone(), date.clone()]));
    assert_eq!(payload["week"], json!(2));
    assert_eq!(payload["count"], json!(1));
    assert_eq!(payload["classes"][0]["date"], json!(date));
    assert_eq!(payload["classes"][0]["weekday"], json!("星期三"));
    assert_eq!(payload["classes"][0]["week"], json!(2));
    assert_eq!(payload["classes"][0]["name"], json!("光纤通信原理"));
    assert_eq!(payload["classes"][0]["time_start"], json!("08:00"));
    assert_eq!(payload["classes"][0]["time_end"], json!("09:35"));
    assert_eq!(payload["classes"][0]["teachers"], json!(["测试教师甲"]));
    assert_eq!(payload["classes"][0]["rooms"], json!(["3-105"]));
    assert_eq!(
        fs::read(&cache).expect("read cache after query"),
        before,
        "a cached query must not refresh the snapshot"
    );
}

#[test]
fn cached_calendar_is_week_ordered_and_monday_anchored() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    let (cache, before) = write_cache(&sandbox, &snapshot.entry);

    let payload = assert_success(&run(&sandbox, &["schedule", "calendar"]));
    assert_eq!(payload["role"], json!("graduate"));
    assert_eq!(payload["from_cache"], json!(true));
    assert_eq!(payload["week_count"], json!(8));
    assert_eq!(payload["weeks"][0]["week"], json!(1));
    assert_eq!(payload["weeks"][0]["monday"], json!(snapshot.monday.iso()));
    assert_eq!(
        payload["weeks"][0]["sunday"],
        json!(snapshot.monday.add_days(6).iso())
    );
    assert_eq!(payload["weeks"][0]["dates"].as_array().unwrap().len(), 7);
    assert_eq!(payload["weeks"][7]["week"], json!(8));
    assert_eq!(
        payload["weeks"][7]["sunday"],
        json!(snapshot.last_date.iso())
    );
    assert_eq!(fs::read(&cache).expect("read cache after calendar"), before);
}

#[test]
fn cached_week_query_resolves_real_dates_and_inclusive_range() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    let (cache, before) = write_cache(&sandbox, &snapshot.entry);

    let payload = assert_success(&run(&sandbox, &["schedule", "--week", "2"]));
    let start = snapshot.monday.add_days(7).iso();
    let end = snapshot.monday.add_days(13).iso();
    assert_eq!(payload["from_cache"], json!(true));
    assert_eq!(payload["range"], json!([start, end]));
    assert_eq!(payload["week"], json!(2));
    assert_eq!(payload["count"], json!(1));
    assert_eq!(
        payload["classes"][0]["date"],
        json!(snapshot.class_date.iso())
    );
    assert_eq!(
        fs::read(&cache).expect("read cache after week query"),
        before
    );
}

#[test]
fn cached_export_writes_an_anonymized_ics_with_real_dates() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    let (cache, before) = write_cache(&sandbox, &snapshot.entry);
    let out = sandbox.root().join("week.ics");

    let payload = assert_success(&run(
        &sandbox,
        &[
            "schedule",
            "export",
            "--out",
            out.to_str().unwrap(),
            "--no-open-folder",
        ],
    ));
    assert_eq!(payload["from_cache"], json!(true));
    assert_eq!(payload["events"], json!(4));
    assert_eq!(payload["path"], json!(out.to_str().unwrap()));

    let ics = fs::read_to_string(&out).expect("read exported ICS");
    assert!(ics.contains("\r\n"), "ICS must use CRLF: {ics:?}");
    assert_eq!(ics.matches("BEGIN:VEVENT").count(), 4);
    assert!(ics.contains(&format!(
        "DTSTART;TZID=Asia/Shanghai:{}T080000",
        snapshot.class_date.ics_date()
    )));
    assert!(ics.contains(&format!(
        "DTEND;TZID=Asia/Shanghai:{}T093500",
        snapshot.class_date.ics_date()
    )));
    assert!(ics.contains(&format!(
        "DTSTART;TZID=Asia/Shanghai:{}T080000",
        snapshot.second_date.ics_date()
    )));
    assert!(ics.contains(&format!(
        "DTSTART;TZID=Asia/Shanghai:{}T113000",
        snapshot.last_date.ics_date()
    )));
    assert!(ics.contains("SUMMARY:光纤通信原理"));
    assert!(ics.contains("LOCATION:[西土城] 3-105"));
    for line in ics.split("\r\n") {
        assert!(
            line.as_bytes().len() <= 76,
            "ICS line exceeds the RFC 5545 fold width ({} bytes): {line:?}",
            line.as_bytes().len()
        );
    }
    assert_eq!(
        fs::read(&cache).expect("read cache after export"),
        before,
        "export must not refresh the snapshot"
    );
}

#[test]
fn ics_folds_long_utf8_lines() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    let mut entry = snapshot.entry.clone();
    let long_name = "很长的合成课程名称".repeat(8);
    entry["courses"] = json!([{
        "name": long_name,
        "weekday_index": 2,
        "weeks": [2],
        "period_start": 1,
        "period_end": 2,
        "time_start": "08:00",
        "time_end": "09:35",
        "teachers": [],
        "rooms": [],
        "campus": ""
    }]);
    write_credentials(&sandbox, USER, "graduate");
    write_cache(&sandbox, &entry);
    let out = sandbox.root().join("long.ics");

    let payload = assert_success(&run(
        &sandbox,
        &[
            "schedule",
            "export",
            "--out",
            out.to_str().unwrap(),
            "--no-open-folder",
        ],
    ));
    assert_eq!(payload["events"], json!(1));
    let ics = fs::read_to_string(&out).expect("read exported ICS");
    assert!(ics.contains("BEGIN:VEVENT"));
    assert!(ics.contains("\r\n"), "ICS must use CRLF: {ics:?}");
    assert!(
        ics.contains("\r\n "),
        "the long SUMMARY must have a folded continuation: {ics:?}"
    );
    for line in ics.split("\r\n") {
        assert!(
            line.as_bytes().len() <= 76,
            "folded line is too wide ({} bytes): {line:?}",
            line.as_bytes().len()
        );
    }

    // RFC 5545 unfolding: remove CRLF plus the single leading continuation
    // space, then compare the original summary byte-for-byte.
    let unfolded = ics.replace("\r\n ", "");
    let summary_line = unfolded
        .lines()
        .find(|line| line.starts_with("SUMMARY:"))
        .expect("unfolded SUMMARY line");
    assert_eq!(summary_line, format!("SUMMARY:{long_name}"));
    assert!(
        !ics.lines().any(|line| line == summary_line),
        "the complete SUMMARY must not fit on one physical line: {ics:?}"
    );
}

#[cfg(unix)]
#[test]
fn export_succeeds_even_when_opening_the_folder_fails() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    write_cache(&sandbox, &snapshot.entry);

    let bin = sandbox.root().join("fake-bin");
    fs::create_dir(&bin).expect("create fake bin");
    let sentinel = sandbox.root().join("opener-invoked");
    let opener = bin.join("open");
    fs::write(
        &opener,
        "#!/bin/sh\nprintf invoked > \"$BUPT_TEST_OPEN_SENTINEL\"\nexit 9\n",
    )
    .expect("write failing opener");
    let mut permissions = fs::metadata(&opener).expect("stat opener").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&opener, permissions).expect("make opener executable");

    let out = sandbox.root().join("opener-failure.ics");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let invocation = Invocation(
        network_guarded_command(&sandbox)
            .env("PATH", path)
            .env("BUPT_TEST_OPEN_SENTINEL", &sentinel)
            .args(["schedule", "export", "--out", out.to_str().unwrap()])
            .output()
            .expect("run export with failing opener"),
    );
    let payload = assert_success(&invocation);
    assert_eq!(payload["events"], json!(4));
    assert!(
        out.exists(),
        "the ICS must exist despite the opener failure"
    );
    assert_eq!(
        fs::read_to_string(&sentinel).expect("fake opener was not invoked"),
        "invoked"
    );
}

#[cfg(unix)]
#[test]
fn export_ignores_planted_temp_symlink_and_preexisting_temp_file() {
    use std::os::unix::fs::symlink;

    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    write_cache(&sandbox, &snapshot.entry);
    let out = sandbox.root().join("secure-temp.ics");
    let predictable_temp = out.with_extension("ics.tmp");

    fs::write(&predictable_temp, b"PRESERVE REGULAR TEMP").expect("write old temp file");
    assert_success(&run(
        &sandbox,
        &[
            "schedule",
            "export",
            "--out",
            out.to_str().unwrap(),
            "--no-open-folder",
        ],
    ));
    assert_eq!(
        fs::read(&predictable_temp).expect("read old temp file"),
        b"PRESERVE REGULAR TEMP",
        "the helper must not reuse or truncate the predictable temp path"
    );

    fs::remove_file(&predictable_temp).expect("remove old temp file");
    let victim = sandbox.root().join("victim");
    fs::write(&victim, b"UNRELATED VICTIM").expect("write unrelated victim");
    symlink(&victim, &predictable_temp).expect("plant temp symlink");

    assert_success(&run(
        &sandbox,
        &[
            "schedule",
            "export",
            "--out",
            out.to_str().unwrap(),
            "--no-open-folder",
        ],
    ));
    assert_eq!(
        fs::read(&victim).expect("read unrelated victim"),
        b"UNRELATED VICTIM",
        "the helper must not follow a planted temp symlink"
    );
    assert!(
        fs::symlink_metadata(&predictable_temp)
            .expect("stat planted symlink")
            .file_type()
            .is_symlink(),
        "the planted symlink must remain a link"
    );
    assert_eq!(
        fs::read_link(&predictable_temp).expect("read planted symlink"),
        victim
    );
    assert!(
        fs::read_to_string(&out)
            .expect("read exported ICS")
            .contains("BEGIN:VCALENDAR")
    );
}

// ---------------------------------------------------------------------------
// Unusable, foreign and unattributed snapshots are refused with a refresh hint.
// ---------------------------------------------------------------------------

#[test]
fn corrupt_and_wrong_version_caches_require_an_explicit_update() {
    let cases = [
        ("corrupt", b"{not json".to_vec()),
        (
            "wrong-version",
            serde_json::to_vec(&json!({
                "version": 999,
                "role": "graduate",
                "courses": [],
                "calendar": {}
            }))
            .unwrap(),
        ),
        (
            "missing-courses",
            serde_json::to_vec(&json!({
                "version": 2,
                "username": USER,
                "role": "graduate",
                "calendar": {}
            }))
            .unwrap(),
        ),
    ];

    for (label, bytes) in cases {
        let sandbox = Sandbox::new();
        write_credentials(&sandbox, USER, "graduate");
        let cache = cache_path(&sandbox);
        fs::write(&cache, &bytes).expect("write unusable cache");
        let invocation = run(&sandbox, &["schedule", "calendar"]);
        assert_refresh_required(invocation, &cache, &bytes, label);
    }
}

#[test]
fn unattributed_v1_cache_is_refused_instead_of_guessed() {
    let snapshot = synthetic_snapshot(USER, "graduate");
    let mut entry = snapshot.entry.clone();
    entry["version"] = json!(1);
    entry
        .as_object_mut()
        .expect("snapshot object")
        .remove("username");
    assert_snapshot_refused(&entry, snapshot.class_date, "v1-unattributed");
}

#[test]
fn cache_owned_by_another_account_is_refused() {
    let snapshot = synthetic_snapshot(OTHER_USER, "graduate");
    assert_snapshot_refused(&snapshot.entry, snapshot.class_date, "other-account");
}

#[test]
fn cache_for_another_role_is_refused() {
    let snapshot = synthetic_snapshot(USER, "undergraduate");
    assert_snapshot_refused(&snapshot.entry, snapshot.class_date, "other-role");
}

#[test]
fn out_of_range_week_points_at_explicit_update_and_keeps_the_snapshot() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    let (cache, before) = write_cache(&sandbox, &snapshot.entry);

    let payload = assert_usage(run(&sandbox, &["schedule", "--week", "9"]));
    assert!(
        error_text(&payload).contains("schedule update"),
        "out-of-range week should tell the user how to refresh: {payload}"
    );
    assert_eq!(fs::read(&cache).expect("read unchanged cache"), before);
}

#[test]
fn invalid_weekday_entries_are_ignored_not_wrapped_or_fabricated() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    let mut entry = snapshot.entry.clone();
    entry["courses"] = json!([
        {
            "name": "越界课程A",
            "weekday_index": -1,
            "weeks": [2],
            "period_start": 1,
            "period_end": 1,
            "time_start": "08:00",
            "time_end": "08:45",
            "teachers": [],
            "rooms": [],
            "campus": ""
        },
        {
            "name": "越界课程B",
            "weekday_index": 7,
            "weeks": [2],
            "period_start": 1,
            "period_end": 1,
            "time_start": "08:00",
            "time_end": "08:45",
            "teachers": [],
            "rooms": [],
            "campus": ""
        },
        {
            "name": "越界课程C",
            "weekday_index": 99,
            "weeks": [2],
            "period_start": 1,
            "period_end": 1,
            "time_start": "08:00",
            "time_end": "08:45",
            "teachers": [],
            "rooms": [],
            "campus": ""
        }
    ]);
    write_credentials(&sandbox, USER, "graduate");
    let (cache, before) = write_cache(&sandbox, &entry);
    let date = snapshot.class_date.iso();

    let payload = assert_success(&run(&sandbox, &["schedule", "--date", &date]));
    assert_eq!(payload["count"], json!(0));
    assert_eq!(payload["classes"], json!([]));
    assert_eq!(fs::read(&cache).expect("read cache after query"), before);
}

#[test]
fn missing_snapshot_and_session_report_auth_without_fabricating_cache() {
    let sandbox = Sandbox::new();
    write_credentials(&sandbox, USER, "graduate");

    let invocation = run(&sandbox, &["schedule"]);
    assert_eq!(
        invocation.code(),
        3,
        "a missing CAS session must be an auth error; stdout={:?}; stderr={:?}",
        String::from_utf8_lossy(&invocation.0.stdout),
        String::from_utf8_lossy(&invocation.0.stderr)
    );
    assert!(invocation.0.stdout.is_empty());
    let payload = invocation.stderr_json();
    assert_schema(&payload);
    assert_eq!(payload["error"]["type"], json!("auth"));
    let text = error_text(&payload);
    assert!(
        text.contains("会话") && text.contains("login"),
        "the refusal must say that a CAS session is required: {text}"
    );
    assert!(
        !cache_path(&sandbox).exists(),
        "a failed refresh must not create a fabricated snapshot"
    );
}

#[test]
fn manual_update_without_a_session_preserves_the_existing_snapshot() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    let (cache, before) = write_cache(&sandbox, &snapshot.entry);

    let invocation = run(&sandbox, &["schedule", "update"]);
    assert_eq!(invocation.code(), 3);
    assert!(invocation.0.stdout.is_empty());
    let payload = invocation.stderr_json();
    assert_schema(&payload);
    assert_eq!(payload["error"]["type"], json!("auth"));
    let text = error_text(&payload);
    assert!(
        text.contains("会话") && text.contains("login"),
        "manual refresh must point at the missing CAS session: {text}"
    );
    assert_eq!(
        fs::read(&cache).expect("read unchanged cache"),
        before,
        "a failed manual refresh must preserve the previous snapshot"
    );
    assert!(!cache.with_extension("json.tmp").exists());
}

// ---------------------------------------------------------------------------
// Role routing: undergraduate-only commands refuse graduate accounts before
// any source is contacted. Unsupported roles are not guessed either.
// ---------------------------------------------------------------------------

#[test]
fn graduate_scores_still_refused_by_undergraduate_jwgl_commands() {
    let sandbox = Sandbox::new();
    write_credentials(&sandbox, USER, "graduate");

    // `classrooms` is intentionally absent here: graduate accounts now route
    // to the public source. That success path is covered only by injected
    // transport tests in-process; a process test must never fetch the real
    // third-party site.
    let payload = assert_usage(run(&sandbox, &["scores"]));
    let text = error_text(&payload);
    assert!(
        text.contains("本科教务"),
        "scores must explain that it reads the undergraduate registrar: {text}"
    );
    assert!(
        fs::read_dir(sandbox.root().join("cache"))
            .expect("read cache dir")
            .next()
            .is_none(),
        "scores contacted a source before refusing the role"
    );
}

#[test]
fn classrooms_help_discloses_public_source_without_contacting_it() {
    let sandbox = Sandbox::new();
    // A corrupt credentials file must not turn `help` into a network call or
    // an auth gate: help is plain text and reads no business state.
    fs::write(config_path(&sandbox), b"{not json").expect("write corrupt synthetic credentials");
    let invocation = run(&sandbox, &["help", "classrooms"]);
    assert_eq!(invocation.code(), 0);
    let text = String::from_utf8_lossy(&invocation.0.stdout);
    assert!(
        text.contains("where-to-study"),
        "classrooms help must disclose the public source: {text}"
    );
}

#[test]
fn classrooms_rejects_corrupt_or_incomplete_credentials_as_auth() {
    // A credentials file that exists but cannot prove a complete registration
    // is never treated as anonymous: no source is contacted and no state is
    // created. Only a confirmed-missing file may use the public source, and
    // that success path is covered by injected transport tests (a process
    // test would fetch the real site).
    let cases: &[(&str, Vec<u8>)] = &[
        ("corrupt", b"{not json".to_vec()),
        ("empty-object", b"{}".to_vec()),
        (
            "missing-password",
            serde_json::to_vec(&json!({"username": USER, "role": "graduate"})).unwrap(),
        ),
        (
            "missing-username",
            serde_json::to_vec(&json!({"password": PASSWORD, "role": "graduate"})).unwrap(),
        ),
    ];
    for (label, bytes) in cases {
        let sandbox = Sandbox::new();
        fs::write(config_path(&sandbox), bytes).expect("write synthetic credentials");
        let invocation = run(&sandbox, &["classrooms"]);
        assert_eq!(
            invocation.code(),
            3,
            "{label}: broken local config must be auth 3, not anonymous; stdout={:?}; stderr={:?}",
            String::from_utf8_lossy(&invocation.0.stdout),
            String::from_utf8_lossy(&invocation.0.stderr)
        );
        assert!(
            invocation.0.stdout.is_empty(),
            "{label}: no success document"
        );
        let payload = invocation.stderr_json();
        assert_schema(&payload);
        assert_eq!(
            payload["error"]["type"],
            json!("auth"),
            "{label}: {payload}"
        );
        assert!(
            fs::read_dir(sandbox.root().join("cache"))
                .expect("read cache dir")
                .next()
                .is_none(),
            "{label}: must not create cache/session state"
        );
    }
}

#[test]
fn undergraduate_mobile_commands_require_a_bound_session_before_network() {
    let sandbox = Sandbox::new();
    write_credentials(&sandbox, USER, "undergraduate");

    for args in [
        &["exams"][..],
        &["scores"][..],
        &["classrooms"][..],
        &["schedule", "update"][..],
    ] {
        let command = args[0];
        let invocation = run(&sandbox, args);
        assert_eq!(
            invocation.code(),
            if cfg!(unix) { 3 } else { 5 },
            "{command}: a native bound session is required; stdout={:?}; stderr={:?}",
            String::from_utf8_lossy(&invocation.0.stdout),
            String::from_utf8_lossy(&invocation.0.stderr)
        );
        assert!(invocation.0.stdout.is_empty());
        let payload = invocation.stderr_json();
        assert_schema(&payload);
        assert_eq!(payload["ok"], json!(false));
        assert_eq!(
            payload["error"]["type"],
            json!(if cfg!(unix) { "auth" } else { "upstream" })
        );
        assert!(
            fs::read_dir(sandbox.root().join("cache"))
                .expect("read cache dir")
                .next()
                .is_none(),
            "{command}: must not create state before a verified session exists"
        );
    }
}

#[test]
fn graduate_exams_without_a_session_is_an_auth_error_before_any_request() {
    let sandbox = Sandbox::new();
    write_credentials(&sandbox, USER, "graduate");

    let invocation = run(&sandbox, &["exams"]);
    assert_eq!(
        invocation.code(),
        3,
        "missing CAS session must stop before any HTTPS request; stdout={:?}; stderr={:?}",
        String::from_utf8_lossy(&invocation.0.stdout),
        String::from_utf8_lossy(&invocation.0.stderr)
    );
    assert!(invocation.0.stdout.is_empty());
    let payload = invocation.stderr_json();
    assert_schema(&payload);
    assert_eq!(payload["error"]["type"], json!("auth"));
    let text = error_text(&payload);
    assert!(text.contains("会话") && text.contains("login"));
    assert!(
        fs::read_dir(sandbox.root().join("cache"))
            .expect("read cache dir")
            .next()
            .is_none(),
        "the graduate source must not write state before the session check"
    );
}

#[test]
fn role_guards_only_refuse_graduate_accounts_not_unknown_passwords() {
    let sandbox = Sandbox::new();
    // Missing password stops before any source is contacted, so this can test
    // role routing without campus network.
    for (command, role) in [("exams", "graduate"), ("scores", "undergraduate")] {
        fs::write(
            config_path(&sandbox),
            serde_json::to_vec_pretty(&json!({
                "username": USER,
                "role": role
            }))
            .expect("serialize incomplete synthetic credentials"),
        )
        .expect("write incomplete synthetic credentials");

        let invocation = run(&sandbox, &[command]);
        assert_eq!(
            invocation.code(),
            3,
            "{command}: expected auth exit for missing password; stdout={:?}; stderr={:?}",
            String::from_utf8_lossy(&invocation.0.stdout),
            String::from_utf8_lossy(&invocation.0.stderr)
        );
        assert!(invocation.0.stdout.is_empty());
        let payload = invocation.stderr_json();
        assert_schema(&payload);
        assert_eq!(payload["ok"], json!(false));
        assert_eq!(payload["error"]["type"], json!("auth"));
        let text = error_text(&payload);
        assert!(
            !text.contains("本科教务"),
            "{command}: the undergraduate-only guard fired for role={role}: {text}"
        );
        assert!(
            fs::read_dir(sandbox.root().join("cache"))
                .expect("read cache dir")
                .next()
                .is_none(),
            "{command}: source state was written before credential validation"
        );
    }
}

#[test]
fn unsupported_role_is_rejected_before_backend_selection() {
    let sandbox = Sandbox::new();
    write_credentials(&sandbox, USER, "visitor");

    for command in ["scores", "classrooms"] {
        let payload = assert_usage(run(&sandbox, &[command]));
        let text = error_text(&payload);
        assert!(
            text.contains("role") || text.contains("身份"),
            "{command} must reject an unsupported role explicitly: {text}"
        );
        assert!(
            fs::read_dir(sandbox.root().join("cache"))
                .expect("read cache dir")
                .next()
                .is_none(),
            "{command} touched the cache/session for an unsupported role"
        );
    }
}

#[test]
fn passwordless_profile_cannot_read_a_matching_snapshot() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    fs::write(
        config_path(&sandbox),
        serde_json::to_vec_pretty(&json!({
            "username": USER,
            "role": "graduate"
        }))
        .expect("serialize passwordless synthetic profile"),
    )
    .expect("write passwordless synthetic profile");
    let (cache, before) = write_cache(&sandbox, &snapshot.entry);
    let out = sandbox.root().join("passwordless.ics");
    let date = snapshot.class_date.iso();

    for args in snapshot_read_commands(&date, &out) {
        let invocation = run_owned(&sandbox, &args);
        assert_eq!(
            invocation.code(),
            3,
            "passwordless profile must fail auth; stdout={:?}; stderr={:?}",
            String::from_utf8_lossy(&invocation.0.stdout),
            String::from_utf8_lossy(&invocation.0.stderr)
        );
        assert!(invocation.0.stdout.is_empty());
        let payload = invocation.stderr_json();
        assert_schema(&payload);
        assert_eq!(payload["ok"], json!(false));
        assert_eq!(payload["error"]["type"], json!("auth"));
        assert_eq!(
            fs::read(&cache).expect("read snapshot after auth refusal"),
            before
        );
        assert!(!cache.with_extension("json.tmp").exists());
    }
    assert!(
        !out.exists(),
        "passwordless profile must not create an export file"
    );
}

#[test]
fn environment_credentials_do_not_fill_a_passwordless_profile() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    fs::write(
        config_path(&sandbox),
        serde_json::to_vec_pretty(&json!({
            "username": USER,
            "role": "graduate"
        }))
        .expect("serialize passwordless synthetic profile"),
    )
    .expect("write passwordless synthetic profile");
    let (cache, before) = write_cache(&sandbox, &snapshot.entry);
    let date = snapshot.class_date.iso();

    let invocation = Invocation(
        network_guarded_command(&sandbox)
            .env("BUPT_USERNAME", USER)
            .env("BUPT_PASSWORD", PASSWORD)
            .env("BUPT_ROLE", "graduate")
            .args(["schedule", "--date", &date])
            .output()
            .expect("run with explicit synthetic environment credentials"),
    );
    assert_eq!(
        invocation.code(),
        3,
        "environment passwords must not activate credentials.json; stdout={:?}; stderr={:?}",
        String::from_utf8_lossy(&invocation.0.stdout),
        String::from_utf8_lossy(&invocation.0.stderr)
    );
    assert!(invocation.0.stdout.is_empty());
    let payload = invocation.stderr_json();
    assert_schema(&payload);
    assert_eq!(payload["ok"], json!(false));
    assert_eq!(payload["error"]["type"], json!("auth"));
    assert_eq!(
        fs::read(&cache).expect("read cache after auth refusal"),
        before
    );
}

#[test]
fn environment_credentials_do_not_override_saved_account_or_role() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    write_cache(&sandbox, &snapshot.entry);
    let date = snapshot.class_date.iso();

    let invocation = Invocation(
        network_guarded_command(&sandbox)
            .env("BUPT_USERNAME", OTHER_USER)
            .env("BUPT_PASSWORD", PASSWORD)
            .env("BUPT_ROLE", "undergraduate")
            .args(["schedule", "--date", &date])
            .output()
            .expect("run with conflicting synthetic environment credentials"),
    );
    let payload = assert_success(&invocation);
    assert_eq!(payload["role"], json!("graduate"));
    assert_eq!(payload["from_cache"], json!(true));
    assert_eq!(payload["count"], json!(1));
}

#[test]
fn date_arguments_require_ascii_yyyy_mm_dd_and_valid_year() {
    let sandbox = Sandbox::new();
    let cases = [
        "+026-01-01",
        "0000-01-01",
        "2026-1-01",
        "2026-01-1",
        "2026-01-+1",
        "２０２６-01-01",
        "2026-02-30",
        "2023-02-29",
    ];
    for date in cases {
        assert_usage(run(&sandbox, &["schedule", "--date", date]));
    }
    assert!(
        fs::read_dir(sandbox.root().join("cache"))
            .expect("read cache dir")
            .next()
            .is_none(),
        "invalid dates must be rejected before cache access"
    );
}

#[test]
fn date_outside_the_current_term_reports_the_range_without_switching_terms() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    let (cache, before) = write_cache(&sandbox, &snapshot.entry);
    let term_start = snapshot.monday.iso();
    let term_end = snapshot.last_date.iso();

    let payload = assert_usage(run(&sandbox, &["schedule", "--date", "2024-02-29"]));
    let text = error_text(&payload);
    assert!(
        text.contains("2024-02-29") && text.contains(&term_start) && text.contains(&term_end),
        "the refusal must report the requested date and the selected term range: {text}"
    );
    assert_eq!(
        fs::read(&cache).expect("read unchanged snapshot"),
        before,
        "an out-of-term --date must not refresh or replace the snapshot"
    );
}

#[test]
fn export_rejects_invalid_start_or_end_clocks_and_preserves_an_existing_file() {
    for (label, field, value, expected) in [
        ("坏开始时钟课程", "time_start", "25:00", "开始时间"),
        ("坏结束时钟课程", "time_end", "09:60", "结束时间"),
    ] {
        let sandbox = Sandbox::new();
        let snapshot = synthetic_snapshot(USER, "graduate");
        let mut entry = snapshot.entry.clone();
        let mut invalid = json!({
            "name": label,
            "weekday_index": 2,
            "weeks": [2],
            "period_start": 1,
            "period_end": 1,
            "time_start": "08:00",
            "time_end": "09:35",
            "teachers": [],
            "rooms": [],
            "campus": ""
        });
        invalid[field] = json!(value);
        entry["courses"] = json!([
            {
                "name": "有效合成课程",
                "weekday_index": 2,
                "weeks": [2],
                "period_start": 1,
                "period_end": 2,
                "time_start": "08:00",
                "time_end": "09:35",
                "teachers": [],
                "rooms": [],
                "campus": ""
            },
            invalid
        ]);
        write_credentials(&sandbox, USER, "graduate");
        write_cache(&sandbox, &entry);
        let out = sandbox.root().join("clocks.ics");
        fs::write(&out, b"OLD ICS").expect("write pre-existing export");

        let invocation = run(
            &sandbox,
            &[
                "schedule",
                "export",
                "--out",
                out.to_str().unwrap(),
                "--no-open-folder",
            ],
        );
        assert_eq!(
            invocation.code(),
            5,
            "{label}: invalid course clocks are an upstream data error; stdout={:?}; stderr={:?}",
            String::from_utf8_lossy(&invocation.0.stdout),
            String::from_utf8_lossy(&invocation.0.stderr)
        );
        assert!(invocation.0.stdout.is_empty());
        let payload = invocation.stderr_json();
        assert_schema(&payload);
        assert_eq!(payload["ok"], json!(false));
        let text = error_text(&payload);
        assert!(
            text.contains(label) && text.contains(expected),
            "{label}: the error must name the affected course and {expected}: {text}"
        );
        assert_eq!(
            fs::read(&out).expect("read preserved export"),
            b"OLD ICS",
            "{label}: a failed export must not overwrite an existing .ics"
        );
        assert!(!out.with_extension("ics.tmp").exists());
    }
}

#[test]
fn export_normalizes_recognizable_times_and_allows_missing_teacher_or_room() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    let mut entry = snapshot.entry.clone();
    entry["courses"] = json!([{
        "name": "可识别时间课程",
        "weekday_index": 2,
        "weeks": [2],
        "period_start": 1,
        "period_end": 1,
        "time_start": " 8：00 ",
        "time_end": "0935"
    }]);
    write_credentials(&sandbox, USER, "graduate");
    write_cache(&sandbox, &entry);
    let out = sandbox.root().join("normalized.ics");

    let payload = assert_success(&run(
        &sandbox,
        &[
            "schedule",
            "export",
            "--out",
            out.to_str().unwrap(),
            "--no-open-folder",
        ],
    ));
    assert_eq!(payload["events"], json!(1));
    let ics = fs::read_to_string(&out).expect("read normalized ICS");
    assert!(ics.contains(&format!(
        "DTSTART;TZID=Asia/Shanghai:{}T080000",
        snapshot.class_date.ics_date()
    )));
    assert!(ics.contains(&format!(
        "DTEND;TZID=Asia/Shanghai:{}T093500",
        snapshot.class_date.ics_date()
    )));
    assert!(ics.contains("SUMMARY:可识别时间课程"));
    assert!(
        !ics.contains("LOCATION:"),
        "missing teacher/room is allowed"
    );
}

#[test]
fn export_rejects_missing_calendar_dates_and_names_the_course() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    let mut entry = snapshot.entry.clone();
    entry["courses"] = json!([{
        "name": "缺日期课程",
        "weekday_index": 2,
        "weeks": [99],
        "period_start": 1,
        "period_end": 1,
        "time_start": "08:00",
        "time_end": "08:45",
        "teachers": [],
        "rooms": [],
        "campus": ""
    }]);
    write_credentials(&sandbox, USER, "graduate");
    write_cache(&sandbox, &entry);
    let out = sandbox.root().join("missing-date.ics");
    fs::write(&out, b"OLD ICS").expect("write pre-existing export");

    let invocation = run(
        &sandbox,
        &[
            "schedule",
            "export",
            "--out",
            out.to_str().unwrap(),
            "--no-open-folder",
        ],
    );
    assert_ne!(invocation.code(), 0);
    assert!(invocation.0.stdout.is_empty());
    let payload = invocation.stderr_json();
    assert_schema(&payload);
    let text = error_text(&payload);
    assert!(
        text.contains("缺日期课程") && text.contains("日期"),
        "the error must name the course and the missing date: {text}"
    );
    assert_eq!(
        fs::read(&out).expect("read preserved export"),
        b"OLD ICS",
        "a failed export must not overwrite an existing .ics"
    );
}

#[test]
fn export_counts_real_events_and_escapes_injected_line_breaks() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    let mut entry = snapshot.entry.clone();
    entry["courses"] = json!([{
        "name": "BEGIN:VEVENT\r\n伪造课程\nEND:VEVENT",
        "weekday_index": 2,
        "weeks": [2],
        "period_start": 1,
        "period_end": 2,
        "time_start": "08:00",
        "time_end": "09:35",
        "teachers": [],
        "rooms": ["BEGIN:VEVENT"],
        "campus": ""
    }]);
    write_credentials(&sandbox, USER, "graduate");
    write_cache(&sandbox, &entry);
    let out = sandbox.root().join("literals.ics");

    let payload = assert_success(&run(
        &sandbox,
        &[
            "schedule",
            "export",
            "--out",
            out.to_str().unwrap(),
            "--no-open-folder",
        ],
    ));
    assert_eq!(payload["events"], json!(1));
    let ics = fs::read_to_string(&out).expect("read escaped ICS");
    assert_eq!(
        ics.split("\r\n")
            .filter(|line| *line == "BEGIN:VEVENT")
            .count(),
        1,
        "literal BEGIN:VEVENT text must not create another event line: {ics:?}"
    );
    assert_eq!(
        ics.split("\r\n")
            .filter(|line| *line == "END:VEVENT")
            .count(),
        1,
        "literal END:VEVENT text must not close the event early: {ics:?}"
    );
    let unfolded = ics.replace("\r\n ", "");
    assert!(unfolded.contains("SUMMARY:BEGIN:VEVENT\\n伪造课程\\nEND:VEVENT"));
    assert!(unfolded.contains("LOCATION:BEGIN:VEVENT"));
    assert!(!ics.lines().any(|line| line == "伪造课程"));
}

// ---------------------------------------------------------------------------
// Weekday selectors, current-week defaults and damaged teaching calendars.
// A complete calendar with no session on the asked day is a successful
// empty answer; a missing, holed or duplicated teaching-week date is not.
// ---------------------------------------------------------------------------

#[test]
fn bare_schedule_returns_the_current_teaching_week_and_tomorrow_follows_the_calendar() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    let (cache, before) = write_cache(&sandbox, &snapshot.entry);
    let today = local_today();
    let monday = monday_of(today);

    let payload = assert_success(&run(&sandbox, &["schedule"]));
    assert_eq!(payload["label"], json!("本周"));
    assert_eq!(payload["week"], json!(4));
    assert_eq!(
        payload["range"],
        json!([monday.iso(), monday.add_days(6).iso()])
    );
    assert_eq!(payload["count"], json!(1));
    assert_eq!(payload["classes"][0]["name"], json!("今日合成课程"));
    assert_eq!(payload["classes"][0]["date"], json!(today.iso()));

    let tomorrow = today.add_days(1);
    let tomorrow_week = if today.weekday_index() == 6 { 5 } else { 4 };
    let payload = assert_success(&run(&sandbox, &["schedule", "--tomorrow"]));
    assert_eq!(payload["range"], json!([tomorrow.iso(), tomorrow.iso()]));
    assert_eq!(payload["week"], json!(tomorrow_week));
    assert_eq!(payload["label"], json!(tomorrow.iso()));
    assert_eq!(payload["count"], json!(0));
    assert_eq!(fs::read(&cache).expect("read cache after queries"), before);
}

#[test]
fn no_class_day_in_a_complete_calendar_still_succeeds() {
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    write_cache(&sandbox, &snapshot.entry);
    // Week 2 Monday has no synthetic course, but its date is present.
    let date = snapshot.monday.add_days(7).iso();

    let payload = assert_success(&run(&sandbox, &["schedule", "--date", &date]));
    assert_eq!(payload["week"], json!(2));
    assert_eq!(payload["range"], json!([date.clone(), date]));
    assert_eq!(payload["count"], json!(0));
    assert_eq!(payload["classes"], json!([]));
}

#[test]
fn conflicting_schedule_selectors_are_usage_before_business_state() {
    let today = local_today().iso();
    let cases: Vec<Vec<String>> = vec![
        vec!["schedule".into(), "--today".into(), "--tomorrow".into()],
        vec![
            "schedule".into(),
            "--today".into(),
            "--date".into(),
            today.clone(),
        ],
        vec![
            "schedule".into(),
            "--tomorrow".into(),
            "--week".into(),
            "4".into(),
        ],
        vec![
            "schedule".into(),
            "--today".into(),
            "--week".into(),
            "4".into(),
        ],
        vec![
            "schedule".into(),
            "--week".into(),
            "4".into(),
            "--date".into(),
            today.clone(),
        ],
        vec!["schedule".into(), "--raw".into(), "--today".into()],
        vec!["schedule".into(), "--today".into(), "calendar".into()],
    ];

    // With a usable snapshot, every conflict is refused and nothing changes.
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    write_credentials(&sandbox, USER, "graduate");
    let (cache, before) = write_cache(&sandbox, &snapshot.entry);
    for args in &cases {
        let payload = assert_usage(run_owned(&sandbox, args));
        let text = error_text(&payload);
        assert!(
            text.contains("只能选一个") || text.contains("不能同时"),
            "{args:?}: conflict must say only one selector may be used: {text}"
        );
        assert_eq!(
            fs::read(&cache).expect("read unchanged cache"),
            before,
            "{args:?}: a conflict must not rewrite the snapshot"
        );
    }

    // Without credentials or a cache, the same conflicts are still usage
    // errors: selector validation precedes credential and cache loading.
    let bare = Sandbox::new();
    for args in &cases {
        let payload = assert_usage(run_owned(&bare, args));
        let text = error_text(&payload);
        assert!(
            !text.contains("credentials are not configured"),
            "{args:?}: conflict validation ran after credential loading: {text}"
        );
    }
    let cache_dir = bare.root().join("cache");
    if cache_dir.exists() {
        assert!(
            fs::read_dir(&cache_dir)
                .expect("read bare cache dir")
                .next()
                .is_none(),
            "conflicting selectors must not create business state"
        );
    }
}

#[test]
fn broken_calendar_dates_are_not_reported_as_no_classes() {
    let snapshot = synthetic_snapshot(USER, "graduate");
    let mut missing_current = snapshot.entry.clone();
    missing_current["calendar"]
        .as_object_mut()
        .expect("calendar object")
        .remove("4");
    let mut missing_first = snapshot.entry.clone();
    missing_first["calendar"]
        .as_object_mut()
        .expect("calendar object")
        .remove("1");
    let mut holed = snapshot.entry.clone();
    holed["calendar"]["4"][2] = json!("");
    let mut duplicate_within = snapshot.entry.clone();
    duplicate_within["calendar"]["4"][3] = duplicate_within["calendar"]["4"][2].clone();
    let mut duplicate_across = snapshot.entry.clone();
    duplicate_across["calendar"]["5"][0] = duplicate_across["calendar"]["4"][6].clone();
    let mut short_week = snapshot.entry.clone();
    short_week["calendar"]["4"]
        .as_array_mut()
        .expect("week four dates")
        .pop();
    let mut misaligned = snapshot.entry.clone();
    misaligned["calendar"]["4"] = json!(
        (0..7)
            .map(|offset| snapshot.monday.add_days(22 + offset).iso())
            .collect::<Vec<_>>()
    );
    let bare: Vec<String> = vec!["schedule".to_string()];
    let cases: Vec<(Value, Vec<String>, &str)> = vec![
        (missing_current, bare.clone(), "缺少第 4 周"),
        (missing_first, bare.clone(), "第 1 教学周"),
        (holed, bare.clone(), "日期"),
        (duplicate_within, bare.clone(), "重复"),
        (duplicate_across, bare.clone(), "重复"),
        (short_week, bare.clone(), "七天"),
        (misaligned, bare.clone(), "星期一"),
    ];

    for (entry, args, needle) in &cases {
        let sandbox = Sandbox::new();
        write_credentials(&sandbox, USER, "graduate");
        let (cache, before) = write_cache(&sandbox, entry);
        let payload = assert_usage(run_owned(&sandbox, args));
        let text = error_text(&payload);
        assert!(
            text.contains(needle),
            "{args:?}: broken calendar must name the problem ({needle}): {text}"
        );
        assert!(
            text.contains("schedule update"),
            "{args:?}: broken calendar must guide a refresh: {text}"
        );
        assert!(
            !text.contains("会话"),
            "{args:?}: a covering but broken snapshot must not scan the network for a session: {text}"
        );
        assert_eq!(
            fs::read(&cache).expect("read unchanged cache"),
            before,
            "{args:?}: a broken-calendar read must preserve the old file"
        );
        // The calendar view must not present the same broken dates as fact.
        let calendar_args = vec!["schedule".to_string(), "calendar".to_string()];
        let payload = assert_usage(run_owned(&sandbox, &calendar_args));
        assert!(
            error_text(&payload).contains("schedule update"),
            "calendar view must guide a refresh for a broken calendar: {payload}"
        );
        assert_eq!(fs::read(&cache).expect("read cache after calendar"), before);
    }
}

#[test]
fn date_in_a_whole_week_break_neither_guesses_nor_prompts_refresh() {
    // Weeks 4..=8 shifted by one calendar week: week numbers stay
    // consecutive and Monday-aligned, with a whole-week break between
    // weeks 3 and 4. The snapshot covers today, and today (the original
    // week 4) falls inside that break, so no selector may guess a week
    // or a no-class answer for it -- and a refresh would return the same
    // legitimate calendar, so the error must not prompt one.
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    let mut entry = snapshot.entry.clone();
    for week in 4..=8 {
        let key = week.to_string();
        entry["calendar"][&key] = json!(
            (0..7)
                .map(|offset| snapshot.monday.add_days(7 * (week - 1) + 7 + offset).iso())
                .collect::<Vec<_>>()
        );
    }
    write_credentials(&sandbox, USER, "graduate");
    let (cache, before) = write_cache(&sandbox, &entry);
    let today = local_today();
    let gap_monday = snapshot.monday.add_days(21).iso();

    let usage_cases: Vec<(Vec<String>, String)> = vec![
        (vec!["schedule".to_string()], today.iso()),
        (
            vec!["schedule".to_string(), "--today".to_string()],
            today.iso(),
        ),
        (
            vec!["schedule".to_string(), "--date".to_string(), today.iso()],
            today.iso(),
        ),
        (
            vec![
                "schedule".to_string(),
                "--date".to_string(),
                gap_monday.clone(),
            ],
            gap_monday.clone(),
        ),
    ];
    for (args, expected_date) in &usage_cases {
        let payload = assert_usage(run_owned(&sandbox, args));
        let text = error_text(&payload);
        assert!(
            text.contains(expected_date)
                && text.contains("未落在任何教学周")
                && text.contains("schedule calendar"),
            "{args:?}: a break date must be named and pointed at the calendar view: {text}"
        );
        assert!(
            !text.contains("schedule update"),
            "{args:?}: a legitimate break must not prompt a refresh: {text}"
        );
        assert_eq!(
            fs::read(&cache).expect("read unchanged cache"),
            before,
            "{args:?}: a break-date query must preserve the snapshot"
        );
    }

    // --tomorrow is in the break too, unless today is the Sunday ending
    // it, in which case tomorrow is the shifted week 4 Monday.
    let tomorrow = today.add_days(1);
    let tomorrow_args = vec!["schedule".to_string(), "--tomorrow".to_string()];
    if today.weekday_index() == 6 {
        let payload = assert_success(&run_owned(&sandbox, &tomorrow_args));
        assert_eq!(payload["week"], json!(4));
        assert_eq!(payload["range"], json!([tomorrow.iso(), tomorrow.iso()]));
    } else {
        let payload = assert_usage(run_owned(&sandbox, &tomorrow_args));
        let text = error_text(&payload);
        assert!(
            text.contains(&tomorrow.iso()) && !text.contains("schedule update"),
            "--tomorrow in a break must name tomorrow without prompting a refresh: {text}"
        );
    }

    // Teaching weeks either side of the break, the calendar view and the
    // export all remain valid on this legitimate calendar.
    let week4_monday = snapshot.monday.add_days(28);
    let payload = assert_success(&run(&sandbox, &["schedule", "--week", "4"]));
    assert_eq!(payload["week"], json!(4));
    assert_eq!(
        payload["range"],
        json!([week4_monday.iso(), week4_monday.add_days(6).iso()])
    );
    assert_eq!(payload["count"], json!(1));

    let payload = assert_success(&run(&sandbox, &["schedule", "calendar"]));
    assert_eq!(payload["week_count"], json!(8));
    assert_eq!(payload["weeks"][3]["monday"], json!(week4_monday.iso()));

    let out = sandbox.root().join("break-export.ics");
    let payload = assert_success(&run(
        &sandbox,
        &[
            "schedule",
            "export",
            "--out",
            out.to_str().unwrap(),
            "--no-open-folder",
        ],
    ));
    assert_eq!(payload["events"], json!(4));
    assert!(
        out.exists(),
        "export on a break calendar must write the .ics"
    );
    assert_eq!(fs::read(&cache).expect("read cache after queries"), before);
}

#[test]
fn export_from_a_broken_file_names_the_course_before_the_calendar_error() {
    // A holed Wednesday date breaks both the calendar and the Wednesday
    // course in week 2; the export error must name that course and must
    // not replace the existing .ics file.
    let sandbox = Sandbox::new();
    let snapshot = synthetic_snapshot(USER, "graduate");
    let mut entry = snapshot.entry.clone();
    entry["calendar"]["2"][2] = json!("");
    write_credentials(&sandbox, USER, "graduate");
    write_cache(&sandbox, &entry);
    let out = sandbox.root().join("broken-export.ics");
    fs::write(&out, b"OLD ICS").expect("write pre-existing export");

    let invocation = run(
        &sandbox,
        &[
            "schedule",
            "export",
            "--out",
            out.to_str().unwrap(),
            "--no-open-folder",
        ],
    );
    assert_eq!(invocation.code(), 5, "export data errors stay upstream 5");
    assert!(invocation.0.stdout.is_empty());
    let payload = invocation.stderr_json();
    let text = error_text(&payload);
    assert!(
        text.contains("光纤通信原理") && text.contains("日期"),
        "export must name the affected course and its date problem: {text}"
    );
    assert_eq!(fs::read(&out).expect("read preserved export"), b"OLD ICS");

    // A missing start time is likewise named, with the old file preserved.
    let sandbox = Sandbox::new();
    let mut entry = snapshot.entry.clone();
    entry["courses"] = json!([{
        "name": "缺时间课程",
        "weekday_index": 2,
        "weeks": [2],
        "period_start": 1,
        "period_end": 1,
        "time_start": "",
        "time_end": "09:35",
        "teachers": [],
        "rooms": [],
        "campus": ""
    }]);
    write_credentials(&sandbox, USER, "graduate");
    write_cache(&sandbox, &entry);
    let out = sandbox.root().join("missing-time.ics");
    fs::write(&out, b"OLD ICS").expect("write pre-existing export");
    let invocation = run(
        &sandbox,
        &[
            "schedule",
            "export",
            "--out",
            out.to_str().unwrap(),
            "--no-open-folder",
        ],
    );
    assert_eq!(invocation.code(), 5);
    let text = error_text(&invocation.stderr_json());
    assert!(
        text.contains("缺时间课程") && text.contains("开始时间"),
        "missing-time export must name the course: {text}"
    );
    assert_eq!(fs::read(&out).expect("read preserved export"), b"OLD ICS");
}

#[test]
fn schedule_and_exams_help_name_the_current_week_and_enrolled_course_exams() {
    let sandbox = Sandbox::new();
    let schedule_help =
        String::from_utf8_lossy(&run(&sandbox, &["help", "schedule"]).0.stdout).into_owned();
    assert_eq!(run(&sandbox, &["help", "schedule"]).code(), 0);
    for needle in [
        "current teaching week",
        "containing today",
        "teaching week N",
        "only one",
    ] {
        assert!(
            schedule_help.contains(needle),
            "schedule help must contain {needle:?}:\n{schedule_help}"
        );
    }
    let exams_help =
        String::from_utf8_lossy(&run(&sandbox, &["help", "exams"]).0.stdout).into_owned();
    for needle in ["enrolled-course", "not admission exams"] {
        assert!(
            exams_help.contains(needle),
            "exams help must contain {needle:?}:\n{exams_help}"
        );
    }
}
