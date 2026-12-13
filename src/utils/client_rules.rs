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
