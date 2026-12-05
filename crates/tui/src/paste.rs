//! Reads the clipboard of the machine e3code runs on, using platform clipboard tools.
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The image types T3 Code accepts, in order of preference.
#[cfg(unix)]
const IMAGES: [(&str, &str); 4] = [
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/webp", "webp"),
    ("image/gif", "gif"),
];

pub enum Clip {
    /// A temporary copy of the image. Whoever uploads it deletes it.
    Image(PathBuf),
    Text(String),
}

#[cfg(unix)]
pub fn copy(text: &str) -> std::io::Result<()> {
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(crate::text::osc52(text).as_bytes())?;
    stdout.flush()
}

#[cfg(windows)]
pub fn copy(text: &str) -> std::io::Result<()> {
    let mut child = Command::new("clip.exe")
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    // The BOM tells clip.exe to read UTF-16LE instead of the console code page.
    let bytes: Vec<_> = std::iter::once(0xfeff)
        .chain(text.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    let written = child.stdin.take().unwrap().write_all(&bytes);
    let status = child.wait()?;
    written?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "clip.exe exited with {status}"
        )))
    }
}

fn output(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|_| format!("Install {program} to paste from the clipboard."))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err("The clipboard is empty.".into())
    }
}

#[cfg(unix)]
pub fn read() -> Result<Clip, String> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let types = if wayland {
        output("wl-paste", &["--list-types"])?
    } else {
        output("xclip", &["-selection", "clipboard", "-o", "-t", "TARGETS"])?
    };
    let types = String::from_utf8_lossy(&types);
    let get = |mime: &str| {
        if wayland {
            output("wl-paste", &["--no-newline", "--type", mime])
        } else {
            output("xclip", &["-selection", "clipboard", "-o", "-t", mime])
        }
    };
    let image = IMAGES
        .iter()
        .find(|(mime, _)| types.lines().any(|t| t == *mime));
    if let Some((mime, extension)) = image {
        return save(&get(mime)?, extension).map(Clip::Image);
    }
    let text = get(if wayland { "text" } else { "UTF8_STRING" })?;
    Ok(Clip::Text(String::from_utf8_lossy(&text).into_owned()))
}

#[cfg(windows)]
pub fn read() -> Result<Clip, String> {
    let bytes = output(
        "powershell.exe",
        &[
            "-NoProfile",
            "-STA",
            "-Command",
            r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
$stdout = [Console]::OpenStandardOutput()
$image = [System.Windows.Forms.Clipboard]::GetImage()
if ($null -ne $image) {
    $stdout.WriteByte(1)
    $png = New-Object IO.MemoryStream
    $image.Save($png, [System.Drawing.Imaging.ImageFormat]::Png)
    $png.Position = 0
    $png.CopyTo($stdout)
    $png.Dispose()
    $image.Dispose()
} else {
    $stdout.WriteByte(0)
    $text = [Text.Encoding]::UTF8.GetBytes([System.Windows.Forms.Clipboard]::GetText())
    $stdout.Write($text, 0, $text.Length)
}
$stdout.Flush()
"#,
        ],
    )?;
    match bytes.split_first() {
        Some((1, png)) => save(png, "png").map(Clip::Image),
        Some((0, text)) => Ok(Clip::Text(String::from_utf8_lossy(text).into_owned())),
        _ => Err("Could not read the Windows clipboard.".into()),
    }
}

/// Writes the image in its own temporary directory.
fn save(bytes: &[u8], extension: &str) -> Result<PathBuf, String> {
    let directory = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("e3code-paste-{}", crate::app::now_ms()));
    let path = directory.join(format!("image.{extension}"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    let created = {
        options.mode(0o600);
        std::fs::DirBuilder::new().mode(0o700).create(&directory)
    };
    #[cfg(windows)]
    let created = std::fs::create_dir(&directory);
    created
        .and_then(|()| options.open(&path))
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|error| format!("Could not save the pasted image: {error}"))?;
    Ok(path)
}

/// Deletes a pasted image and the folder made for it.
pub fn discard(path: &Path) {
    let _ = std::fs::remove_file(path);
    if let Some(folder) = path.parent()
        && folder
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("e3code-paste-"))
    {
        let _ = std::fs::remove_dir(folder);
    }
}
