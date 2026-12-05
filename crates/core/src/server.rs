use crate::auth::{Descriptor, fail, read_descriptor, validate_origin};
use crate::private_fs;
use crate::{ConnectError, Options};
use reqwest::Client;
use serde::Deserialize;
use std::fs::{self, File, TryLockError};
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep, timeout};
use url::Url;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(45);
const POLL: Duration = Duration::from_millis(150);
const PROBE_TIMEOUT: Duration = Duration::from_millis(800);

#[derive(Deserialize)]
struct Runtime {
    version: u32,
    pid: u32,
    origin: String,
}

#[derive(Deserialize)]
struct Pairing {
    credential: String,
}

pub(crate) struct LocalServer {
    base_dir: PathBuf,
}

impl LocalServer {
    pub fn new(options: &Options, home: Option<&Path>) -> Result<Self, ConnectError> {
        let base_dir = options
            .base_dir
            .clone()
            .or_else(|| {
                std::env::var_os("T3CODE_HOME")
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| home.map(|home| home.join(".t3")))
            .filter(|path| !path.to_string_lossy().trim().is_empty())
            .ok_or_else(|| fail("Cannot locate the T3 Code data directory"))?;
        let base_dir = match (base_dir.strip_prefix("~"), home) {
            (Ok(relative), Some(home)) => home.join(relative),
            _ => base_dir,
        };
        // An absolute argument also keeps the CLI from interpreting relative paths differently.
        let base_dir = std::path::absolute(base_dir)
            .map_err(|_| fail("Cannot resolve the T3 Code data directory"))?;
        Ok(Self { base_dir })
    }

    async fn discover(&self, http: &Client) -> Result<Option<(Url, Descriptor)>, ConnectError> {
        let state = self.base_dir.join("userdata");
        let data = match fs::read(state.join("server-runtime.json")) {
            Ok(data) => data,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(fail("Could not read the local T3 Code runtime file")),
        };
        let Ok(runtime) = serde_json::from_slice::<Runtime>(&data) else {
            return Ok(None);
        };
        if runtime.version != 1 {
            return Err(fail("Unsupported local T3 Code runtime file"));
        }
        let Ok(origin) = Url::parse(&runtime.origin) else {
            return Ok(None);
        };
        if !process_exists(runtime.pid) || validate_origin(&origin, true, false).is_err() {
            return Ok(None);
        }
        let Ok(Ok(descriptor)) = timeout(PROBE_TIMEOUT, read_descriptor(http, &origin)).await
        else {
            return Ok(None);
        };
        // A port can be recycled by a different T3 server. Match the runtime to this home
        // before issuing or sending any credentials.
        if !fs::read_to_string(state.join("environment-id"))
            .is_ok_and(|id| id.trim() == descriptor.environment_id)
        {
            return Ok(None);
        }
        Ok(Some((origin, descriptor)))
    }

    pub async fn resolve(
        &self,
        http: &Client,
        status: impl Fn(&str),
    ) -> Result<(Url, Descriptor), ConnectError> {
        if let Some(server) = self.discover(http).await? {
            return Ok(server);
        }

        private_fs::create_dir(&self.base_dir)
            .map_err(|_| fail("Could not create the T3 Code data directory"))?;
        let lock = private_file(&self.base_dir.join(".e3code-start.lock"), false)
            .map_err(|_| fail("Could not open the T3 Code startup lock"))?;
        // This lock serializes e3code launch attempts. T3 keeps its own lifetime ownership lock,
        // including when a desktop app, service, or other CLI starts at the same time.
        status("Starting T3 Code server…");
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => sleep(POLL).await,
                Err(TryLockError::WouldBlock) => {
                    return Err(fail("Timed out waiting for T3 Code startup"));
                }
                Err(TryLockError::Error(_)) => return Err(fail("Could not lock T3 Code startup")),
            }
        }
        if let Some(server) = self.discover(http).await? {
            return Ok(server);
        }

        let log = self.base_dir.join("e3code-server.log");
        let mut child = self.start(&log)?;
        let mut exited_at = None;
        let result = loop {
            match self.discover(http).await {
                Ok(Some(server)) => break Ok(server),
                Ok(None) => {}
                Err(error) => break Err(error),
            }
            match child.try_wait() {
                Ok(Some(_)) => {
                    // A desktop app or service may have acquired T3's lock before us.
                    let until =
                        *exited_at.get_or_insert_with(|| Instant::now() + Duration::from_secs(3));
                    if Instant::now() >= until {
                        break Err(fail(format!(
                            "T3 Code server exited during startup. See {}",
                            log.display()
                        )));
                    }
                }
                Ok(None) => {}
                Err(_) => break Err(fail("Could not check the T3 Code server process")),
            }
            if Instant::now() >= deadline {
                break Err(fail(format!(
                    "Timed out starting T3 Code server. See {}",
                    log.display()
                )));
            }
            sleep(POLL).await;
        };
        // Reap it if it exits while this client is still running. Dropping the handle leaves it alive.
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        result
    }

    fn cli(&self) -> Command {
        #[cfg(unix)]
        let mut command = Command::new("t3");
        #[cfg(windows)]
        let mut command = Command::new(windows_cli());
        #[cfg(windows)]
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        command
            .stdin(Stdio::null())
            .env_remove("VITE_DEV_SERVER_URL")
            .env_remove("T3CODE_BOOTSTRAP_FD");
        command
    }

    fn start(&self, log: &Path) -> Result<Child, ConnectError> {
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|listener| listener.local_addr())
            .map_err(|_| fail("Could not find a free loopback port for T3 Code"))?
            .port()
            .to_string();
        let output =
            private_file(log, true).map_err(|_| fail("Could not open the T3 Code server log"))?;
        let errors = output
            .try_clone()
            .map_err(|_| fail("Could not open the T3 Code server log"))?;

        // Unlike `t3 serve`, desktop mode with no bootstrap FD suppresses the startup
        // pairing URL and QR code. It does not require the desktop app or a launcher.
        let mut command = self.cli();
        command
            .args([
                "--mode",
                "desktop",
                "--no-browser",
                "--host",
                "127.0.0.1",
                "--port",
                &port,
            ])
            .arg("--base-dir")
            .arg(&self.base_dir)
            .env("T3CODE_AUTO_BOOTSTRAP_PROJECT_FROM_CWD", "false")
            .env("T3CODE_TAILSCALE_SERVE", "false")
            .env("T3CODE_LOG_WS_EVENTS", "false")
            .args(["--log-level", "info"])
            .stdout(output)
            .stderr(errors);
        #[cfg(unix)]
        // SAFETY: setsid is async-signal-safe and the closure does not allocate or access parent state.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command.spawn().map_err(cli_error)
    }

    pub async fn pair(&self) -> Result<String, ConnectError> {
        let mut command = self.cli();
        command
            .args([
                "auth", "pairing", "create", "--label", "e3code", "--ttl", "5m", "--json",
            ])
            .arg("--base-dir")
            .arg(&self.base_dir)
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let output = timeout(Duration::from_secs(15), command.output())
            .await
            .map_err(|_| fail("Timed out creating a local T3 Code pairing credential"))?
            .map_err(cli_error)?;
        if !output.status.success() {
            return Err(fail(
                "Could not pair automatically with local T3 Code. Retry with a pairing link from T3 Code.",
            ));
        }
        serde_json::from_slice::<Pairing>(&output.stdout)
            .ok()
            .map(|pairing| pairing.credential)
            .filter(|credential| !credential.is_empty())
            .ok_or_else(|| fail("The T3 CLI returned an invalid pairing credential"))
    }
}

fn private_file(path: &Path, append: bool) -> io::Result<File> {
    let file = private_fs::options()
        .write(true)
        .append(append)
        .create(true)
        .truncate(false)
        .open(path)?;
    let meta = file.metadata()?;
    if !private_fs::regular_file(&meta) {
        return Err(io::Error::other("Expected a private regular file"));
    }
    Ok(file)
}

#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // Signal 0 checks existence and does not signal the process.
    pid > 0
        && (unsafe { libc::kill(pid, 0) } == 0
            || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

#[cfg(windows)]
fn process_exists(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    if pid == 0 {
        return false;
    }
    // SAFETY: the handle is checked before use and closed after the nonblocking wait.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return io::Error::last_os_error().raw_os_error() == Some(ERROR_ACCESS_DENIED as i32);
        }
        let alive = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
        CloseHandle(handle);
        alive
    }
}

#[cfg(windows)]
fn windows_cli() -> PathBuf {
    // The upstream PowerShell installer publishes a t3.cmd shim on PATH.
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|directory| directory.is_absolute())
        .flat_map(|directory| ["t3.exe", "t3.cmd"].map(|name| directory.join(name)))
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("t3.exe"))
}

fn cli_error(error: io::Error) -> ConnectError {
    if error.kind() == io::ErrorKind::NotFound {
        fail("T3 CLI (`t3`) was not found on PATH. Install T3 Code's CLI and try again.")
    } else {
        fail(format!("Could not run the T3 CLI: {error}"))
    }
}
