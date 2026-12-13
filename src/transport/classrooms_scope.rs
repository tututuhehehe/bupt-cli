//! Dedicated two-source transport for `bupt classrooms`.
//!
//! The composite accepts exactly three shapes of request and nothing else:
//! one anonymous GET of the public where-to-study endpoint with no custom
//! headers and no body, handled by an independent curl reader, and the
//! original undergraduate mobile-JWGL requests — the fixed lazy-login POST
//! and the two `todayClassrooms` GETs — handed to [`super::CampusCurl`] for
//! its own scoped validation (including the login route's body and header
//! rules). A public-shaped
//! request that is not exactly compliant is refused here; it is never
//! retried with campus headers, and no other destination is reachable
//! through this transport. The public host is deliberately absent from the
//! campus allowlist.

use super::{CampusCurl, CurlExec, Request, Response, Transport};
use crate::cli::{CliError, CliResult};
use std::time::Duration;

pub(crate) const PUBLIC_CLASSROOMS_URL: &str = "https://where-to-study.cn/api/get_data";
const MOBILE_CLASSROOMS_01: &str =
    "https://jwglweixin.bupt.edu.cn/bjyddx/todayClassrooms?campusId=01";
const MOBILE_CLASSROOMS_04: &str =
    "https://jwglweixin.bupt.edu.cn/bjyddx/todayClassrooms?campusId=04";
/// The fixed lazy mobile-login endpoint used by `identity` when an
/// undergraduate token is missing or expired. Only this exact POST may
/// join the two classrooms GETs into the campus transport; the campus
/// layer revalidates its form body and headers.
const MOBILE_LOGIN_URL: &str = "https://jwglweixin.bupt.edu.cn/bjyddx/login";

pub(crate) fn is_public_classrooms_request(request: &Request) -> bool {
    request.method == "GET"
        && request.url == PUBLIC_CLASSROOMS_URL
        && request.headers.is_empty()
        && request.body.is_empty()
}

fn is_mobile_login_request(request: &Request) -> bool {
    request.method == "POST" && request.url == MOBILE_LOGIN_URL
}

fn is_mobile_classrooms_request(request: &Request) -> bool {
    request.method == "GET"
        && matches!(
            request.url.as_str(),
            MOBILE_CLASSROOMS_01 | MOBILE_CLASSROOMS_04
        )
}

/// Anonymous reader for the single public endpoint, backed by the system
/// curl with the shared bounded arguments (TLS only, no proxy environment,
/// no external curl config, zero redirects, no automatic retry, response
/// size cap). No header is added beyond curl's own defaults: the request
/// carries no school credential, referer, or body.
pub(crate) struct PublicClassroomsCurl {
    timeout: Duration,
    exec: Box<dyn CurlExec>,
}

impl PublicClassroomsCurl {
    pub(crate) fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            exec: Box::new(super::SystemCurl {
                program: super::system_curl_program(),
            }),
        }
    }
}

impl Transport for PublicClassroomsCurl {
    fn send(&mut self, request: Request) -> CliResult<Response> {
        if !is_public_classrooms_request(&request) || self.timeout.is_zero() {
            return Err(rejected());
        }
        let mut args = super::base_curl_arguments(self.timeout);
        args.extend([
            "--request".into(),
            "GET".into(),
            "--url".into(),
            PUBLIC_CLASSROOMS_URL.into(),
            "--write-out".into(),
            format!("{}%{{http_code}}", super::STATUS_MARKER).into(),
        ]);
        let output = self.exec.exec(&args, &[]).map_err(|_| network_failure())?;
        if !output.success {
            return Err(network_failure());
        }
        // Discard the library reader's error wording: the public source has
        // its own failure surface and never echoes the response body.
        super::parse_curl_output(&output.stdout).map_err(|_| network_failure())
    }
}

/// Production composite used only for `classrooms` when no transport is
/// injected: public requests go to the anonymous reader, the original
/// mobile-JWGL login POST and classrooms GETs go to the campus transport,
/// everything else is refused without touching either.
pub(crate) struct ClassroomsTransport {
    public: Box<dyn Transport>,
    campus: Box<dyn Transport>,
}

impl ClassroomsTransport {
    pub(crate) fn new(timeout: Duration) -> Self {
        Self {
            public: Box::new(PublicClassroomsCurl::new(timeout)),
            campus: Box::new(CampusCurl::new(timeout)),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_transports(public: Box<dyn Transport>, campus: Box<dyn Transport>) -> Self {
        Self { public, campus }
    }
}

impl Transport for ClassroomsTransport {
    fn send(&mut self, request: Request) -> CliResult<Response> {
        if is_public_classrooms_request(&request) {
            return self.public.send(request);
        }
        if is_mobile_classrooms_request(&request) || is_mobile_login_request(&request) {
            return self.campus.send(request);
        }
        Err(rejected())
    }
}

fn rejected() -> CliError {
    CliError::new(5, "upstream", "classrooms request rejected", "")
}

fn network_failure() -> CliError {
    CliError::new(
        4,
        "network",
        "public classrooms request failed",
        "Check network connectivity and retry `bupt classrooms`.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::CurlOutput;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::ffi::OsString;
    use std::rc::Rc;

    #[derive(Default)]
    struct Journal {
        calls: Vec<(Vec<OsString>, Vec<u8>)>,
    }

    struct FakeCurl {
        journal: Rc<RefCell<Journal>>,
        outputs: VecDeque<CliResult<CurlOutput>>,
    }

    impl FakeCurl {
        fn new(outputs: Vec<CliResult<CurlOutput>>) -> (Self, Rc<RefCell<Journal>>) {
            let journal = Rc::new(RefCell::new(Journal::default()));
            (
                Self {
                    journal: Rc::clone(&journal),
                    outputs: outputs.into(),
                },
                journal,
            )
        }
    }

    impl CurlExec for FakeCurl {
        fn exec(&mut self, args: &[OsString], body: &[u8]) -> CliResult<CurlOutput> {
            self.journal
                .borrow_mut()
                .calls
                .push((args.to_vec(), body.to_vec()));
            self.outputs.pop_front().expect("one fake curl output")
        }
    }

    fn public_request() -> Request {
        Request {
            method: "GET",
            url: PUBLIC_CLASSROOMS_URL.into(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn public_curl(
        outputs: Vec<CliResult<CurlOutput>>,
    ) -> (PublicClassroomsCurl, Rc<RefCell<Journal>>) {
        let (exec, journal) = FakeCurl::new(outputs);
        (
            PublicClassroomsCurl {
                timeout: Duration::from_secs(20),
                exec: Box::new(exec),
            },
            journal,
        )
    }

    fn ok_output(body: &[u8], status: &str) -> CliResult<CurlOutput> {
        let mut stdout = body.to_vec();
        stdout.extend_from_slice(super::super::STATUS_MARKER.as_bytes());
        stdout.extend_from_slice(status.as_bytes());
        Ok(CurlOutput {
            stdout,
            success: true,
        })
    }

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn assert_pair(args: &[String], flag: &str, value: &str) {
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == flag && pair[1] == value),
            "missing {flag} {value:?} in {args:?}"
        );
    }

    #[test]
    fn public_reader_uses_one_bounded_anonymous_get() {
        let (mut curl, journal) = public_curl(vec![ok_output(b"{\"code\":0}", "200")]);
        let response = curl.send(public_request()).expect("public response");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"{\"code\":0}");

        let journal = journal.borrow();
        assert_eq!(journal.calls.len(), 1, "exactly one curl invocation");
        let (args, body) = &journal.calls[0];
        assert!(body.is_empty(), "the anonymous GET carries no body");
        let text = strings(args);
        assert_eq!(text[0], "--disable");
        assert_pair(&text, "--proto", "=https");
        assert_pair(&text, "--proxy", "");
        assert_pair(&text, "--max-redirs", "0");
        assert_pair(&text, "--request", "GET");
        assert_pair(&text, "--url", PUBLIC_CLASSROOMS_URL);
        assert_pair(
            &text,
            "--write-out",
            &format!("{}%{{http_code}}", super::super::STATUS_MARKER),
        );
        for forbidden in [
            "--location",
            "--retry",
            "--config",
            "--cookie",
            "--header",
            "--user",
            "--netrc",
            "--referer",
            "--data-binary",
            "--data-raw",
        ] {
            assert!(
                !text.iter().any(|arg| arg == forbidden),
                "found {forbidden} in {text:?}"
            );
        }
    }

    #[test]
    fn public_reader_preserves_a_redirect_status_without_following_it() {
        let (mut curl, _) = public_curl(vec![ok_output(b"", "302")]);
        let response = curl.send(public_request()).expect("redirect is a response");
        assert_eq!(response.status, 302);
    }

    #[test]
    fn public_reader_refuses_noncompliant_requests_before_curl() {
        let (mut curl, journal) = public_curl(Vec::new());
        let mut with_header = public_request();
        with_header
            .headers
            .push(("Cookie".into(), "TEST-ONLY".into()));
        let mut with_body = public_request();
        with_body.body = b"x".to_vec();
        let mut with_query = public_request();
        with_query.url = format!("{PUBLIC_CLASSROOMS_URL}?campus=04");
        let mut post = public_request();
        post.method = "POST";
        let mut lookalike = public_request();
        lookalike.url = "https://where-to-study.cn.evil.invalid/api/get_data".into();
        let mut plain_http = public_request();
        plain_http.url = "http://where-to-study.cn/api/get_data".into();
        for request in [
            with_header,
            with_body,
            with_query,
            post,
            lookalike,
            plain_http,
        ] {
            let error = match curl.send(request) {
                Ok(_) => panic!("noncompliant public request must be refused"),
                Err(error) => error,
            };
            assert_eq!((error.code, error.kind), (5, "upstream"));
            assert!(
                !error.message.contains("public library"),
                "library wording must not leak: {}",
                error.message
            );
        }
        assert!(journal.borrow().calls.is_empty());
    }

    #[test]
    fn public_reader_failures_are_network_errors_without_library_wording() {
        let (mut curl, _) = public_curl(vec![Err(crate::cli::CliError::new(
            4,
            "network",
            "public library request failed",
            "",
        ))]);
        let error = match curl.send(public_request()) {
            Ok(_) => panic!("curl failure must be an error"),
            Err(error) => error,
        };
        assert_eq!((error.code, error.kind), (4, "network"));
        assert!(!error.message.contains("library"), "{}", error.message);

        let (mut curl, _) = public_curl(vec![Ok(CurlOutput {
            stdout: b"partial".to_vec(),
            success: false,
        })]);
        let error = match curl.send(public_request()) {
            Ok(_) => panic!("nonzero curl exit must be an error"),
            Err(error) => error,
        };
        assert_eq!((error.code, error.kind), (4, "network"));
        assert!(!error.message.contains("partial"));
    }

    #[derive(Default)]
    struct StubJournal {
        calls: Vec<(String, String, usize, usize)>,
    }

    struct Stub {
        journal: Rc<RefCell<StubJournal>>,
    }

    impl Stub {
        fn new() -> (Self, Rc<RefCell<StubJournal>>) {
            let journal = Rc::new(RefCell::new(StubJournal::default()));
            (
                Self {
                    journal: Rc::clone(&journal),
                },
                journal,
            )
        }
    }

    impl Transport for Stub {
        fn send(&mut self, request: Request) -> CliResult<Response> {
            self.journal.borrow_mut().calls.push((
                request.method.to_owned(),
                request.url.clone(),
                request.headers.len(),
                request.body.len(),
            ));
            Ok(Response {
                status: 200,
                headers: Vec::new(),
                body: Vec::new(),
            })
        }
    }

    #[test]
    fn composite_routes_only_the_classrooms_shapes() {
        let (public, public_journal) = Stub::new();
        let (campus, campus_journal) = Stub::new();
        let mut transport =
            ClassroomsTransport::with_transports(Box::new(public), Box::new(campus));

        transport.send(public_request()).expect("public shape");
        assert_eq!(public_journal.borrow().calls.len(), 1);
        assert_eq!(campus_journal.borrow().calls.len(), 0);

        for campus_id in ["01", "04"] {
            let mobile = Request {
                method: "GET",
                url: format!(
                    "https://jwglweixin.bupt.edu.cn/bjyddx/todayClassrooms?campusId={campus_id}"
                ),
                headers: vec![("token".into(), "TEST-ONLY".into())],
                body: Vec::new(),
            };
            transport.send(mobile).expect("mobile shape");
        }
        assert_eq!(public_journal.borrow().calls.len(), 1);
        assert_eq!(campus_journal.borrow().calls[0].1, MOBILE_CLASSROOMS_01);
        assert_eq!(campus_journal.borrow().calls[1].1, MOBILE_CLASSROOMS_04);

        // The one lazy mobile login POST the undergraduate token path may
        // make (identity/session.rs) must reach the campus transport too:
        // CampusCurl applies its own strict route/body/header validation.
        let login = Request {
            method: "POST",
            url: "https://jwglweixin.bupt.edu.cn/bjyddx/login".into(),
            headers: vec![
                ("User-Agent".into(), "TEST-ONLY-AGENT".into()),
                ("Accept".into(), "application/json, text/plain, */*".into()),
                (
                    "Content-Type".into(),
                    "application/x-www-form-urlencoded".into(),
                ),
            ],
            body: b"userNo=TEST-ONLY&pwd=TEST-ONLY".to_vec(),
        };
        transport.send(login).expect("mobile login shape");
        assert_eq!(campus_journal.borrow().calls.len(), 3);
        assert_eq!(campus_journal.borrow().calls[2].0, "POST");
        assert_eq!(
            campus_journal.borrow().calls[2].1,
            "https://jwglweixin.bupt.edu.cn/bjyddx/login"
        );
        assert_eq!(public_journal.borrow().calls.len(), 1);

        let rejected_campus_material = [
            // Login-shaped requests that are not the exact fixed POST.
            Request {
                method: "GET",
                url: "https://jwglweixin.bupt.edu.cn/bjyddx/login".into(),
                headers: Vec::new(),
                body: Vec::new(),
            },
            Request {
                method: "POST",
                url: "https://jwglweixin.bupt.edu.cn/bjyddx/login?x=1".into(),
                headers: Vec::new(),
                body: b"userNo=TEST-ONLY&pwd=TEST-ONLY".to_vec(),
            },
            Request {
                method: "POST",
                url: "http://jwglweixin.bupt.edu.cn/bjyddx/login".into(),
                headers: Vec::new(),
                body: b"userNo=TEST-ONLY&pwd=TEST-ONLY".to_vec(),
            },
            // Other mobile endpoints are campus-capable in general but are
            // not part of the classrooms command.
            Request {
                method: "POST",
                url: MOBILE_CLASSROOMS_04.into(),
                headers: vec![("token".into(), "TEST-ONLY".into())],
                body: Vec::new(),
            },
            Request {
                method: "GET",
                url: "https://jwglweixin.bupt.edu.cn/bjyddx/student/curriculum".into(),
                headers: vec![("token".into(), "TEST-ONLY".into())],
                body: Vec::new(),
            },
            Request {
                method: "POST",
                url: "https://jwglweixin.bupt.edu.cn/bjyddx/student/termGPA".into(),
                headers: Vec::new(),
                body: Vec::new(),
            },
            // Campus material aimed at the public endpoint stays refused.
            Request {
                method: "GET",
                url: PUBLIC_CLASSROOMS_URL.into(),
                headers: vec![("token".into(), "TEST-ONLY".into())],
                body: Vec::new(),
            },
            Request {
                method: "POST",
                url: PUBLIC_CLASSROOMS_URL.into(),
                headers: vec![(
                    "Content-Type".into(),
                    "application/x-www-form-urlencoded".into(),
                )],
                body: b"userNo=TEST-ONLY&pwd=TEST-ONLY".to_vec(),
            },
        ];
        for request in rejected_campus_material {
            let error = match transport.send(request) {
                Ok(_) => panic!("non-classrooms campus shape must be refused"),
                Err(error) => error,
            };
            assert_eq!((error.code, error.kind), (5, "upstream"));
        }
        assert_eq!(public_journal.borrow().calls.len(), 1);
        assert_eq!(campus_journal.borrow().calls.len(), 3);

        let rejected_requests = [
            Request {
                method: "GET",
                url: format!("{PUBLIC_CLASSROOMS_URL}?campus=04"),
                headers: Vec::new(),
                body: Vec::new(),
            },
            Request {
                method: "GET",
                url: PUBLIC_CLASSROOMS_URL.into(),
                headers: vec![("Referer".into(), "https://evil.invalid".into())],
                body: Vec::new(),
            },
            Request {
                method: "POST",
                url: PUBLIC_CLASSROOMS_URL.into(),
                headers: Vec::new(),
                body: Vec::new(),
            },
            Request {
                method: "GET",
                url: "https://jwglweixin.bupt.edu.cn/bjyddx/todayClassrooms?campusId=99".into(),
                headers: Vec::new(),
                body: Vec::new(),
            },
            Request {
                method: "GET",
                url: "https://jwglweixin.bupt.edu.cn/bjyddx/todayClassrooms".into(),
                headers: Vec::new(),
                body: Vec::new(),
            },
            Request {
                method: "GET",
                url: "https://opac.bupt.edu.cn/search-full-result.json".into(),
                headers: Vec::new(),
                body: Vec::new(),
            },
        ];
        for request in rejected_requests {
            let error = match transport.send(request) {
                Ok(_) => panic!("outside both shapes must be refused"),
                Err(error) => error,
            };
            assert_eq!((error.code, error.kind), (5, "upstream"));
        }
        assert_eq!(
            public_journal.borrow().calls.len(),
            1,
            "refused shapes never reach the public reader"
        );
        assert_eq!(
            campus_journal.borrow().calls.len(),
            3,
            "refused shapes never reach the campus transport"
        );
    }

    #[test]
    fn composite_sends_the_public_shape_through_the_fake_curl_only() {
        let (public, journal) = public_curl(vec![ok_output(b"{}", "200")]);
        let (campus, campus_journal) = Stub::new();
        let mut transport =
            ClassroomsTransport::with_transports(Box::new(public), Box::new(campus));
        let response = transport.send(public_request()).expect("public shape");
        assert_eq!(response.status, 200);
        assert_eq!(journal.borrow().calls.len(), 1);
        assert!(campus_journal.borrow().calls.is_empty());
    }
}
