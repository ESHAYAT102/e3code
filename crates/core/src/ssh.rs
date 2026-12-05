//! Reaches another machine's T3 Code server over SSH, the way the desktop app does:
//! find or start the server there, then forward a loopback port to it. Keys must work
//! without a prompt, and the other machine needs a Unix shell and `t3`.
use crate::ConnectError;
use crate::auth::{fail, read_descriptor};
use reqwest::Client;
use serde::Deserialize;
use std::net::{Ipv4Addr, TcpListener};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStdin, Command};
use tokio::time::{Instant, sleep, timeout};
use url::Url;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(75);
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(200);

/// Finds the `t3` command and its data directory. Holds no single quotes: the whole
/// script travels inside a pair of them.
const SETUP: &str = r#"home="${T3CODE_HOME:-$HOME/.t3}"
t3="$(command -v t3 2>/dev/null)"
[ -x "$t3" ] || t3="$HOME/.local/bin/t3"
[ -x "$t3" ] || t3="$home/bin/t3"
[ -x "$t3" ] || { echo e3code-no-t3; exit 0; }
"#;

/// Prints the runtime file of the running server. If there is none, starts the installed
/// background service, or failing that a server of its own.
const SERVER: &str = r#"file="$home/userdata/server-runtime.json"
alive() {
  pid="$(sed -n "s/.*\"pid\":\([0-9][0-9]*\).*/\1/p" "$file" 2>/dev/null | head -n 1)"
  [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null
}
if ! alive; then
  if [ "$home" = "$HOME/.t3" ] && systemctl --user cat t3code.service >/dev/null 2>&1; then
    systemctl --user start t3code.service >/dev/null 2>&1
  else
    mkdir -p "$home"
    T3CODE_AUTO_BOOTSTRAP_PROJECT_FROM_CWD=false T3CODE_TAILSCALE_SERVE=false nohup "$t3" --mode desktop --no-browser --host 127.0.0.1 --port "$port" --base-dir "$home" >>"$home/e3code-server.log" 2>&1 </dev/null &
  fi
  n=0
  until alive; do
    n=$((n+1))
    [ "$n" -lt 45 ] || { echo e3code-no-server; exit 0; }
    sleep 1
  done
fi
printf "e3code-runtime:%s\n" "$(tr -d "\n" <"$file")"
"#;

const PAIR: &str = r#"printf "e3code-pairing:%s\n" "$("$t3" auth pairing create --label e3code --ttl 5m --json --base-dir "$home" 2>/dev/null | tr -d "\n")"
"#;

/// A forwarded port. It closes when dropped, and also when this process dies: the far
/// end only waits for its input to end.
pub(crate) struct Tunnel {
    _child: Child,
    _input: ChildStdin,
}

/// `user@host` or an alias from `~/.ssh/config`; never something `ssh` reads as an option.
pub(crate) fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && !host.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn command(host: &str) -> Command {
    let mut command = Command::new("ssh");
    command
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"])
        // A shared master would keep the forward alive after this client is gone.
        .args(["-o", "ControlMaster=no", "-o", "ControlPath=none"])
        .args([
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=3",
        ])
        .kill_on_drop(true)
        .env_remove("SSH_ASKPASS")
        .arg("-T")
        .arg("--")
        .arg(host);
    command
}

/// The last line of `ssh`'s complaint, without its routine warnings.
fn complaint(host: &str, errors: &str) -> ConnectError {
    let line = errors
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty() && !line.starts_with("**"))
        .unwrap_or("the connection failed");
    fail(format!("SSH to {host}: {line}"))
}

async fn run(host: &str, script: &str) -> Result<String, ConnectError> {
    let mut ssh = command_with(host, &format!("exec sh -lc '{SETUP}{script}'"));
    ssh.stdin(Stdio::null());
    let output = timeout(COMMAND_TIMEOUT, ssh.output())
        .await
        .map_err(|_| fail(format!("SSH to {host} timed out")))?
        .map_err(|error| fail(format!("Could not run ssh: {error}")))?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    if text.lines().any(|line| line == "e3code-no-t3") {
        return Err(fail(format!(
            "{host} has no `t3` command. Install T3 Code's CLI there first."
        )));
    }
    if text.lines().any(|line| line == "e3code-no-server") {
        return Err(fail(format!(
            "The T3 Code server on {host} did not start. See ~/.t3/e3code-server.log there."
        )));
    }
    if !output.status.success() {
        return Err(complaint(host, &String::from_utf8_lossy(&output.stderr)));
    }
    Ok(text)
}

fn command_with(host: &str, remote: &str) -> Command {
    let mut ssh = command(host);
    ssh.arg(remote);
    ssh
}

fn tagged<'a>(output: &'a str, tag: &str) -> Option<&'a str> {
    output.lines().find_map(|line| line.strip_prefix(tag))
}

/// The loopback port the server on `host` listens on.
async fn server_port(host: &str) -> Result<u16, ConnectError> {
    #[derive(Deserialize)]
    struct Runtime {
        origin: String,
    }
    // Only used if there is no server yet. A high port that is unlikely to be taken.
    let port = 40_000 + (uuid::Uuid::new_v4().as_u128() % 20_000) as u16;
    let output = run(host, &format!("port={port}\n{SERVER}")).await?;
    tagged(&output, "e3code-runtime:")
        .and_then(|json| serde_json::from_str::<Runtime>(json).ok())
        .and_then(|runtime| Url::parse(&runtime.origin).ok())
        .and_then(|origin| origin.port_or_known_default())
        .ok_or_else(|| fail(format!("Could not read the T3 Code server state on {host}")))
}

/// Opens the forward and waits until the server answers through it.
pub(crate) async fn open(
    host: &str,
    http: &Client,
    status: &impl Fn(&str),
) -> Result<(Tunnel, Url, crate::auth::Descriptor), ConnectError> {
    if !valid_host(host) {
        return Err(fail("Enter an SSH destination such as user@host"));
    }
    status(&format!("Connecting to {host}…"));
    let remote = server_port(host).await?;
    let local = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .map_err(|_| fail("Could not find a free local port"))?
        .port();
    let mut ssh = Command::new("ssh");
    ssh.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"])
        .args(["-o", "ControlMaster=no", "-o", "ControlPath=none"])
        .args([
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=3",
        ])
        .args(["-o", "ExitOnForwardFailure=yes", "-T", "-L"])
        .arg(format!("127.0.0.1:{local}:127.0.0.1:{remote}"))
        .arg("--")
        .arg(host)
        .arg("cat >/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = ssh
        .spawn()
        .map_err(|error| fail(format!("Could not run ssh: {error}")))?;
    let input = child
        .stdin
        .take()
        .ok_or_else(|| fail("Could not run ssh"))?;
    let origin = Url::parse(&format!("http://127.0.0.1:{local}/"))
        .map_err(|_| fail("Invalid tunnel address"))?;
    let deadline = Instant::now() + TUNNEL_TIMEOUT;
    loop {
        if child.try_wait().ok().flatten().is_some() {
            let mut errors = String::new();
            if let Some(mut pipe) = child.stderr.take() {
                let _ = pipe.read_to_string(&mut errors).await;
            }
            return Err(complaint(host, &errors));
        }
        if let Ok(Ok(descriptor)) =
            timeout(Duration::from_secs(10), read_descriptor(http, &origin)).await
        {
            // Nothing reads the pipe from here on, and a full one would stall ssh.
            if let Some(mut pipe) = child.stderr.take() {
                tokio::spawn(async move {
                    let mut sink = [0; 1024];
                    while pipe.read(&mut sink).await.is_ok_and(|read| read > 0) {}
                });
            }
            let tunnel = Tunnel {
                _child: child,
                _input: input,
            };
            return Ok((tunnel, origin, descriptor));
        }
        if Instant::now() >= deadline {
            return Err(fail(format!(
                "T3 Code on {host} did not answer through SSH"
            )));
        }
        sleep(POLL).await;
    }
}

/// A one-time pairing credential made on `host`. Never logged.
pub(crate) async fn pair(host: &str) -> Result<String, ConnectError> {
    #[derive(Deserialize)]
    struct Pairing {
        credential: String,
    }
    let output = run(host, PAIR).await?;
    tagged(&output, "e3code-pairing:")
        .and_then(|json| serde_json::from_str::<Pairing>(json).ok())
        .map(|pairing| pairing.credential)
        .filter(|credential| !credential.is_empty())
        .ok_or_else(|| fail(format!("Could not create a pairing credential on {host}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_survive_single_quoting_and_hosts_cannot_be_options() {
        for script in [SETUP, SERVER, PAIR] {
            assert!(!script.contains('\''), "{script}");
            #[cfg(unix)]
            let parsed = std::process::Command::new("sh")
                .args(["-n", "-c", &format!("{SETUP}{script}")])
                .status();
            #[cfg(unix)]
            assert!(parsed.is_ok_and(|status| status.success()), "{script}");
        }
        assert!(valid_host("me@box") && valid_host("my-alias"));
        for host in ["", "-oProxyCommand=x", "a b", "a\nb"] {
            assert!(!valid_host(host), "{host:?}");
        }
    }
}
