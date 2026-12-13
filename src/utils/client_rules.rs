use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::{fs, io};

use niri_config::client_rule::Match;
use niri_config::ClientRule;
use smithay::reexports::rustix;

/// Identity of the process that opened a Wayland client connection.
#[derive(Debug)]
pub struct ClientProcess {
    pub pid: i32,
    /// Target of `/proc/<pid>/exe`, or `None` when it is unreadable or not UTF-8.
    pub exe: Option<String>,
}

impl ClientProcess {
    pub fn capture(socket: &UnixStream) -> io::Result<Self> {
        let credentials = rustix::net::sockopt::socket_peercred(socket)?;
        let pid = rustix::process::Pid::as_raw(Some(credentials.pid));

        let exe = match fs::read_link(format!("/proc/{pid}/exe")) {
            Ok(exe) => exe.into_os_string().into_string().ok(),
            Err(err) => {
                trace!("error reading the executable of client pid {pid}: {err}");
                None
            }
        };

        Ok(Self { pid, exe })
    }
}

/// Client rules resolved for one Wayland client connection.
#[derive(Debug, Default, PartialEq)]
pub struct ResolvedClientRules {
    /// Render device that the client should allocate its buffers on instead of the primary one.
    pub render_device: Option<PathBuf>,
}

impl ResolvedClientRules {
    /// `process` is `None` when niri cannot identify the peer process; process matchers then
    /// never match.
    pub fn compute(rules: &[ClientRule], process: Option<&ClientProcess>) -> Self {
        let mut resolved = Self::default();

        for rule in rules {
            let matches = |m: &Match| client_matches(process, m);

            if !(rule.matches.is_empty() || rule.matches.iter().any(matches)) {
                continue;
            }

            if rule.excludes.iter().any(matches) {
                continue;
            }

            if let Some(x) = &rule.render_device {
                resolved.render_device = Some(x.clone());
            }
        }

        resolved
    }
}

fn client_matches(process: Option<&ClientProcess>, m: &Match) -> bool {
    if let Some(exe_re) = &m.exe {
        let Some(exe) = process.and_then(|process| process.exe.as_deref()) else {
            return false;
        };
        if !exe_re.0.is_match(exe) {
            return false;
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use std::io::{ErrorKind, Read as _};
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use niri_config::Config;

    use super::*;

    const HELPER_SOCKET_ENV: &str = "NIRI_CLIENT_RULES_HELPER_SOCKET";

    #[test]
    fn resolves_render_device() {
        const DEVICE: &str = "/dev/dri/renderD129";
        const APP: &str = r#"
            client-rule {
                match exe="^/usr/bin/app$"
                render-device "/dev/dri/renderD129"
            }
        "#;
        const EITHER_APP: &str = r#"
            client-rule {
                match exe="^/usr/bin/a$"
                match exe="^/usr/bin/b$"
                render-device "/dev/dri/renderD129"
            }
        "#;
        const APP_EXCEPT_BETA: &str = r#"
            client-rule {
                match exe="^/usr/bin/app"
                exclude exe="-beta$"
                render-device "/dev/dri/renderD129"
            }
        "#;
        const LAST_DEVICE_WINS: &str = r#"
            client-rule {
                match exe="app"
                render-device "/dev/dri/renderD128"
            }
            client-rule {
                match exe="app"
                render-device "/dev/dri/renderD129"
            }
            client-rule {
                match exe="app"
            }
            client-rule {
                match exe="other"
                render-device "/dev/dri/renderD130"
            }
        "#;
        const ALL_CLIENTS: &str = r#"
            client-rule {
                render-device "/dev/dri/renderD129"
            }
        "#;
        const ALL_CLIENTS_EXCEPT_BETA: &str = r#"
            client-rule {
                exclude exe="-beta$"
                render-device "/dev/dri/renderD129"
            }
        "#;

        /// Exe of the client process: `None` is an unknown process, and `Some(None)` is a known
        /// process with an unknown exe.
        type Exe = Option<Option<&'static str>>;
        let exe = |exe| Some(Some(exe));
        let cases: &[(&str, &str, Exe, Option<&str>)] = &[
            ("exe matches", APP, exe("/usr/bin/app"), Some(DEVICE)),
            ("exe does not match", APP, exe("/usr/bin/other"), None),
            (
                "any match applies",
                EITHER_APP,
                exe("/usr/bin/b"),
                Some(DEVICE),
            ),
            (
                "exclude wins",
                APP_EXCEPT_BETA,
                exe("/usr/bin/app-beta"),
                None,
            ),
            (
                "not excluded",
                APP_EXCEPT_BETA,
                exe("/usr/bin/app"),
                Some(DEVICE),
            ),
            (
                "last device wins",
                LAST_DEVICE_WINS,
                exe("/usr/bin/app"),
                Some(DEVICE),
            ),
            (
                "no match applies to all",
                ALL_CLIENTS,
                exe("/usr/bin/app"),
                Some(DEVICE),
            ),
            ("unknown process never matches exe", APP, None, None),
            ("unknown exe never matches exe", APP, Some(None), None),
            (
                "unknown process matches no match",
                ALL_CLIENTS,
                None,
                Some(DEVICE),
            ),
            (
                "unknown exe matches no match",
                ALL_CLIENTS,
                Some(None),
                Some(DEVICE),
            ),
            (
                "unknown process not excluded",
                ALL_CLIENTS_EXCEPT_BETA,
                None,
                Some(DEVICE),
            ),
            ("no rules", "", exe("/usr/bin/app"), None),
        ];

        for (name, config, process, expected) in cases {
            let config = Config::parse_mem(config).unwrap();
            let process = process.map(|exe| ClientProcess {
                pid: 1234,
                exe: exe.map(String::from),
            });
            let resolved = ResolvedClientRules::compute(&config.client_rules, process.as_ref());
            assert_eq!(
                resolved.render_device.as_deref(),
                expected.map(Path::new),
                "case: {name}"
            );
        }
    }

    #[test]
    fn captures_peer_process() {
        let socket_path = std::env::temp_dir().join(format!(
            "niri-client-rules-test-{}.sock",
            std::process::id()
        ));
        let _ = fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path).unwrap();
        listener.set_nonblocking(true).unwrap();

        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "utils::client_rules::tests::capture_helper_process",
            ])
            .env(HELPER_SOCKET_ENV, &socket_path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        let socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    if let Some(status) = child.try_wait().unwrap() {
                        panic!("client rules helper exited early: {status}");
                    }
                    if Instant::now() >= deadline {
                        child.kill().unwrap();
                        child.wait().unwrap();
                        panic!("timed out waiting for client rules helper");
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(err) => panic!("error accepting helper connection: {err}"),
            }
        };

        let process = ClientProcess::capture(&socket).unwrap();
        drop(socket);
        drop(listener);
        let _ = fs::remove_file(&socket_path);
        assert!(child.wait().unwrap().success());

        assert_eq!(process.pid, i32::try_from(child.id()).unwrap());
        let expected_exe = std::env::current_exe().unwrap();
        assert_eq!(process.exe.as_deref().map(Path::new), Some(&*expected_exe));
    }

    #[test]
    #[ignore]
    fn capture_helper_process() {
        let socket_path = std::env::var_os(HELPER_SOCKET_ENV).unwrap();
        let mut socket = UnixStream::connect(socket_path).unwrap();
        let mut closed = [0];
        let _ = socket.read(&mut closed);
    }
}
