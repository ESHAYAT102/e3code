//! e3code: T3 Code in your terminal.
mod anim;
mod app;
mod browser;
mod editor;
mod file_pane;
mod herdr;
mod markdown;
mod mentions;
mod paste;
mod picker;
mod popup;
mod projects;
mod request_card;
mod settings;
mod terminal;
#[cfg(test)]
mod tests;
mod text;
mod theme;
mod timeline;
mod usage;
mod view;

use e3_core::{ConnectError, Options};
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind,
};
#[cfg(unix)]
use ratatui::crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

const HELP: &str = "e3code: T3 Code in your terminal

Usage: e3code [--base-dir <T3 data directory>] [--url <server>]
              [--pair <code or link>] [--allow-insecure-http]
       e3code update    Build and install the latest version.

Local connections use the running T3 Code server or start one with `t3` and pair automatically.
For a remote server, create a pairing link in T3 Code under Settings → Sharing & access.
To work with several machines at once, open the palette (ctrl+k) → Machines.
Themes: built in, or add TOML files to ~/.config/e3code/themes/.";

/// Runs the installer when this copy is older than the remote's default branch.
fn update() -> Result<(), String> {
    if let Some(installed) = option_env!("E3CODE_BUILD_REVISION").filter(|id| !id.is_empty()) {
        let repo = std::env::var_os("E3CODE_REPO")
            .filter(|repo| !repo.is_empty())
            .unwrap_or_else(|| "https://get.eshayat.com/e3code.git".into());
        let output = std::process::Command::new("git")
            .args(["ls-remote", "--exit-code", "--"])
            .arg(repo)
            .arg("HEAD")
            .stderr(std::process::Stdio::inherit())
            .output()
            .map_err(|error| format!("Could not check for updates: {error}"))?;
        if !output.status.success() {
            return Err("Could not check for updates from the e3code repository.".into());
        }
        let latest = String::from_utf8_lossy(&output.stdout);
        let latest = latest
            .lines()
            .find_map(|line| line.strip_suffix("\tHEAD"))
            .ok_or("Could not resolve the latest e3code revision.")?;
        if installed == latest {
            println!("e3code is already up to date.");
            return Ok(());
        }
    }

    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let directory = program
        .parent()
        .ok_or("Cannot tell where e3code is installed.")?;
    // The whole script is downloaded before any of it runs.
    #[cfg(unix)]
    let mut installer = std::process::Command::new("sh");
    #[cfg(unix)]
    installer
        .args([
            "-c",
            r#"script=$(curl -fsSL "$1") && printf '%s\n' "$script" | sh"#,
        ])
        .args(["sh", "https://get.eshayat.com/e3code/scripts/install.sh"]);
    #[cfg(windows)]
    let mut installer = std::process::Command::new("powershell.exe");
    #[cfg(windows)]
    installer.args([
        "-NoProfile",
        "-Command",
        "$ErrorActionPreference = 'Stop'; irm https://get.eshayat.com/e3code/scripts/install.ps1 | iex",
    ]);
    let status = installer
        .env("XDG_BIN_HOME", directory)
        .status()
        .map_err(|e| format!("Update failed: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("Update failed.".into())
    }
}

fn options() -> Result<Option<Options>, String> {
    let mut options = Options::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--url" => options.url = Some(value()?),
            "--pair" => options.pair = Some(value()?),
            "--base-dir" => options.base_dir = Some(value()?.into()),
            "--directory" => options.directory = Some(value()?.into()),
            "--allow-insecure-http" => options.allow_insecure_http = true,
            "-h" | "--help" => return Ok(None),
            other => return Err(format!("Unknown argument {other}")),
        }
    }
    Ok(Some(options))
}

fn connect(mut options: Options) -> Result<e3_core::Client, String> {
    match e3_core::connect_hub(options.clone(), |status| eprintln!("{status}")) {
        Ok(client) => Ok(client),
        Err(ConnectError::PairingRequired) if std::io::stdin().is_terminal() => {
            println!("In T3 Code open Settings → Sharing & access and create a pairing link.");
            print!("Paste the pairing link or code: ");
            std::io::stdout().flush().map_err(|e| e.to_string())?;
            let mut line = String::new();
            std::io::stdin()
                .read_line(&mut line)
                .map_err(|e| e.to_string())?;
            options.pair = Some(line.trim().to_string());
            e3_core::connect_hub(options, |status| eprintln!("{status}")).map_err(describe)
        }
        Err(error) => Err(describe(error)),
    }
}

fn describe(error: ConnectError) -> String {
    match error {
        ConnectError::PairingRequired => "Pairing required: create a link in T3 Code Settings → \
             Sharing & access, then run e3code --pair <link>."
            .into(),
        ConnectError::Failed(message) => message,
    }
}

fn enter() -> std::io::Result<ratatui::DefaultTerminal> {
    let terminal = ratatui::try_init()?;
    execute!(std::io::stdout(), EnableMouseCapture)?;
    #[cfg(unix)]
    execute!(
        std::io::stdout(),
        EnableBracketedPaste,
        // Tells ctrl+shift+s from ctrl+s. Terminals without the protocol ignore it.
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    )?;
    Ok(terminal)
}

fn leave() {
    let _ = execute!(std::io::stdout(), DisableMouseCapture);
    #[cfg(unix)]
    let _ = execute!(
        std::io::stdout(),
        PopKeyboardEnhancementFlags,
        DisableBracketedPaste
    );
    ratatui::restore();
}

/// Hands the terminal to the user's shell in `cwd` until they exit it.
fn shell(cwd: &Path) -> std::io::Result<()> {
    leave();
    println!("Shell in {} · exit to return to e3code", cwd.display());
    #[cfg(unix)]
    let program = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
    #[cfg(windows)]
    let program = std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into());
    std::process::Command::new(program)
        .current_dir(cwd)
        .status()
        .map(|_| ())
}

fn run(client: e3_core::Client, mut herdr: Option<herdr::Herdr>) -> std::io::Result<()> {
    let mut app = app::App::new(client.commands, theme::config_dir());
    let mut terminal = enter()?;
    // The default hook restores the screen but knows nothing about mouse capture.
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        leave();
        previous(info);
    }));
    let (pasted, clips) = std::sync::mpsc::channel();
    let mut dirty = true;
    let mut status = String::new();
    let mut last_draw = Instant::now();
    while !app.quit {
        loop {
            match client.events.try_recv() {
                Ok(message) => app.event(message),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    dirty |= app.core_stopped();
                    break;
                }
            }
            dirty = true;
        }
        while let Ok(clip) = clips.try_recv() {
            app.pasted(clip);
            dirty = true;
        }
        dirty |= app.files.poll();
        app.tick();
        if dirty && let Some(herdr) = &mut herdr {
            herdr.update(&app);
        }
        if dirty {
            let next = herdr::status(&herdr::report(&app));
            if next != status {
                let mut out = std::io::stdout();
                out.write_all(next.as_bytes())?;
                out.flush()?;
                status = next;
            }
        }
        // Redraw periodically so relative times and expiring notices stay current.
        let interval = if app.animating() {
            anim::FRAME
        } else {
            Duration::from_secs(1)
        };
        if dirty || last_draw.elapsed() >= interval {
            terminal.draw(|frame| view::draw(frame, &mut app))?;
            last_draw = Instant::now();
            dirty = false;
        }
        if event::poll(Duration::from_millis(30))? {
            loop {
                match event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => app.key(key),
                    Event::Mouse(mouse) => app.mouse(mouse),
                    Event::Paste(text) => app.paste(&text),
                    _ => {}
                }
                dirty = true;
                if app.quit || !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
        if let Some(text) = app.clipboard.take()
            && let Err(error) = paste::copy(&text)
        {
            app.notify(format!("Could not copy to the clipboard: {error}"), true);
        }
        // A slow clipboard owner must not freeze the screen.
        if std::mem::take(&mut app.paste_requested) {
            let pasted = pasted.clone();
            std::thread::spawn(move || pasted.send(paste::read()));
        }
        if let Some(cwd) = app.shell.take() {
            let result = shell(&cwd);
            terminal = enter()?;
            terminal.clear()?;
            // The shell may have replaced the status.
            status.clear();
            if let Err(error) = result {
                app.notify(format!("Shell failed: {error}"), true);
            }
            dirty = true;
        }
    }
    leave();
    print!("{}", herdr::CLEAR);
    std::io::stdout().flush()?;
    if let Some(herdr) = herdr {
        herdr.close();
    }
    Ok(())
}

fn main() {
    let result = if std::env::args().nth(1).as_deref() == Some("update") {
        update()
    } else {
        options().and_then(|options| match options {
            None => {
                println!("{HELP}");
                Ok(())
            }
            Some(options) => connect(options)
                .and_then(|client| run(client, herdr::Herdr::detect()).map_err(|e| e.to_string())),
        })
    };
    if let Err(message) = result {
        eprintln!("{message}");
        std::process::exit(1);
    }
}
