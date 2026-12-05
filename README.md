# e3code

T3 Code in your terminal: the same projects, chats and threads as the app, with an interface modelled on it.

e3code is an early, unofficial client. It talks to the T3 Code server, so what you do here shows up in the app and the other way round.

## Install

You need the [`t3`](https://github.com/pingdotgg/t3code) command for e3code to start a server on its own.

The installer builds e3code from source and copies it to `~/.local/bin` (or `$XDG_BIN_HOME`). It asks before installing a missing git, C compiler or Rust.

Linux and macOS:

```sh
curl -fsSL https://get.eshayat.com/e3code/scripts/install.sh | sh
```

From a checkout:

```sh
./scripts/install.sh
```

Windows PowerShell:

```powershell
irm https://get.eshayat.com/e3code/scripts/install.ps1 | iex
```

From a Windows checkout, run `.\scripts\install.ps1` in PowerShell. The installer uses Git and Rust
1.89 or newer and offers to install either with winget if missing. The default Rust MSVC toolchain
also requires Visual Studio Build Tools with the **Desktop development with C++** workload.
The installer adds `$HOME\.local\bin` (or `$env:XDG_BIN_HOME`) to your user PATH and installs
`e3code.exe` there. Use Windows Terminal.

Linux is what e3code is developed on. macOS is untested, and pasting images does not work there yet.

## Update

```sh
e3code update
```

The updater checks the repository and skips the build if your installed revision is current.
Builds without a recorded revision update once to pick up this check. Restart any open e3code
after installing an update.

## Uninstall

Removes the program and keeps your sign-in, settings and themes:

```sh
curl -fsSL https://get.eshayat.com/e3code/scripts/uninstall.sh | sh
```

Remove those too:

```sh
curl -fsSL https://get.eshayat.com/e3code/scripts/uninstall.sh | sh -s -- --purge
```

On Windows, close e3code and run this in PowerShell:

```powershell
irm https://get.eshayat.com/e3code/scripts/uninstall.ps1 | iex
```

To also remove your saved sign-in, settings and themes:

```powershell
& ([scriptblock]::Create((irm https://get.eshayat.com/e3code/scripts/uninstall.ps1))) -Purge
```

From a checkout, run `.\scripts\uninstall.ps1` with optional `-Purge`.

T3 Code and your threads in `~/.t3` are never touched.

## Run

```sh
e3code
```

| Option | Meaning |
| --- | --- |
| `--url <server>` | Connect to this server. No local server is started. |
| `--pair <code or link>` | Pair with a link from T3 Code, under Settings → Sharing & access. |
| `--base-dir <dir>` | Use another T3 Code data directory. |
| `--allow-insecure-http` | Allow plain HTTP to a remote server. |

### Without the desktop app

If no T3 Code server is running, e3code starts one with `t3` on your usual data and signs in by itself. The server keeps running after you quit, so your agents carry on.

While that server runs, the desktop app cannot open the same data. To use the app again, stop the server. This also stops its agents:

```sh
kill "$(jq .pid ~/.t3/userdata/server-runtime.json)"
```

Windows PowerShell:

```powershell
$runtime = Get-Content "$HOME\.t3\userdata\server-runtime.json" -Raw | ConvertFrom-Json
Stop-Process -Id $runtime.pid
```

### Several machines

e3code can work with other machines running T3 Code beside this one. Their threads and projects share the sidebar, and each thread card names its machine. Open `ctrl+k` → **Machines** to add one:

- **SSH**: enter `user@host` or an alias from `~/.ssh/config`. The login must work without a password prompt, and the machine needs Linux or macOS with `t3` installed. If no T3 server is running there, e3code starts its `t3code` service, or a server of its own.
- **Pairing link**: for anything else, including Windows. Run `t3 pair` there and paste the link. The server has to be reachable from here (`t3 up --lan`, or Tailscale); plain HTTP is accepted only on private and Tailscale addresses.

To add a project on another machine, choose **Add project** and pick the machine. Search, archived threads, pull requests, usage and settings show the machine of the thread you are on. T3 Connect and the desktop app's saved machines are not used.

## Features

- Sidebar with pinned, snoozed and settled threads, and a project menu
- Under 100 columns, the thread list and the chat each take the full window, with a back button in the chat
- Copy and Run buttons on code blocks; Run types shell commands into the thread's terminal
- Right-click menus, message queue, steering, approvals and questions
- Cite, reply to and fork from responses
- Terminals under the chat, the same server-side shells as the app
- Local file sidebar with Yazi and Neovim. Press `F7` to toggle it, or click a local Markdown file or folder link in a response. Relative links resolve from the thread's checkout. Neovim opens files read-only, and closing it returns to Yazi if the browser was already open. Install `yazi` and `nvim` on the machine running e3code.
- Model picker with favorites and effort levels
- Prompt stash, prompt history and per-thread drafts
- Image paste, file browser, `@` files, `$` skills and `/` commands
- Running subagents, usage and settings windows
- Reports its status to [Herdr](https://herdr.dev) when run inside it

## Controls

The mouse works throughout: click, scroll, and right-click for menus.

| Key | Action |
| --- | --- |
| `enter` | Send, or queue while the agent works |
| `ctrl+enter` / `ctrl+g` | Send now to the working agent |
| `@` / `$` / `/` | Mention a file, call a skill, run a command |
| `/q` | Quit e3code |
| `shift+enter` | New line |
| `↑` / `↓` | Earlier prompts |
| `esc` | Interrupt the agent |
| `ctrl+k` | Command palette |
| `ctrl+p` / `ctrl+n` | Switch thread / new thread |
| `ctrl+f` | Search threads |
| `ctrl+o` / `ctrl+e` | Model picker / model options |
| `shift+tab` | Plan or build mode |
| `ctrl+s` | Stash the prompt, or restore from the stash |
| `ctrl+shift+s` / `ctrl+x` | Settle or un-settle the thread |
| `ctrl+v` | Paste text or an image |
| `ctrl+z` / `ctrl+y` | Undo / redo |
| `ctrl+←` / `ctrl+→` | Move by word |
| `ctrl+backspace` | Delete a word |
| `ctrl+tab` / `ctrl+shift+tab` | Next / previous thread in the sidebar |
| `ctrl+q` or `ctrl+b` | Toggle the sidebar (in a narrow window, switch between list and chat) |
| Drag the sidebar's edge | Resize the sidebar |
| `ctrl+d` | View changes |
| ``ctrl+` `` | Open or close the terminal |
| `ctrl+t` | Open a local shell |
| `F7` | Toggle the local file sidebar |
| `ctrl+r` | Show reasoning |
| `ctrl+u` | Load earlier messages |
| `ctrl+c ctrl+c` | Quit |

Your terminal or multiplexer may keep some of these for itself. Pasting images needs `wl-paste` (Wayland) or `xclip` (X11).

## Themes

Built in: `t3`, `terminal`, `catppuccin`, `tokyonight`, `gruvbox` and `light`. The terminal's own background shows through; only menus, popovers and your messages are filled.

Add your own as `~/.config/e3code/themes/<name>.toml`. Any key you leave out comes from `terminal`:

```toml
text = "#e6e4ee"
accent = "#9b8cff"
bubble = "#3b3160"
```

Keys: `text`, `muted`, `faint`, `accent`, `border`, `popup`, `popup_active`, `green`, `yellow`, `red`, `blue`, `orange`, `bubble`.

## Development

```sh
cargo fmt
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p e3code
```

`crates/core` talks to T3 Code, and `crates/tui` is the interface.

## License

[MIT](LICENSE)
