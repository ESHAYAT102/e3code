//! Reads the clipboard of the machine e3code runs on, through wl-paste or xclip.
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The image types T3 Code accepts, in order of preference.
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

/// Writes a file only this user can read, alone in a new folder so that it can be
/// given any name.
fn save(bytes: &[u8], extension: &str) -> Result<PathBuf, String> {
    let directory = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("e3code-paste-{}", crate::app::now_ms()));
    let path = directory.join(format!("image.{extension}"));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .and_then(|()| {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
        })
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
