//! Themes colour foregrounds. Backgrounds are used only by menus, popovers and, so they are
//! easy to find, the user's own messages (`bubble`).
use ratatui::style::{Color, Modifier, Style};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Theme {
    pub name: String,
    pub text: Color,
    pub muted: Color,
    pub faint: Color,
    pub accent: Color,
    pub border: Color,
    pub popup: Color,
    pub popup_active: Color,
    pub green: Color,
    pub yellow: Color,
    pub red: Color,
    pub blue: Color,
    pub orange: Color,
    pub bubble: Color,
}

const KEYS: [&str; 13] = [
    "text",
    "muted",
    "faint",
    "accent",
    "border",
    "popup",
    "popup_active",
    "green",
    "yellow",
    "red",
    "blue",
    "orange",
    "bubble",
];

const BUILTIN: [(&str, [&str; 13]); 6] = [
    (
        "t3",
        [
            "#e6e4ee", "#9a96a8", "#66627a", "#9b8cff", "#464058", "#2c2740", "#443a68", "#5fd38d",
            "#e8c468", "#f2787c", "#6cb6ff", "#d97757", "#3b3160",
        ],
    ),
    (
        "terminal",
        [
            "reset", "gray", "darkgray", "magenta", "darkgray", "black", "darkgray", "green",
            "yellow", "red", "blue", "lightred", "black",
        ],
    ),
    (
        "catppuccin",
        [
            "#cdd6f4", "#a6adc8", "#6c7086", "#cba6f7", "#45475a", "#313244", "#45475a", "#a6e3a1",
            "#f9e2af", "#f38ba8", "#89b4fa", "#fab387", "#3e3a5c",
        ],
    ),
    (
        "tokyonight",
        [
            "#c0caf5", "#9aa5ce", "#565f89", "#7aa2f7", "#3b4261", "#24283b", "#364a82", "#9ece6a",
            "#e0af68", "#f7768e", "#7dcfff", "#ff9e64", "#2e3c64",
        ],
    ),
    (
        "gruvbox",
        [
            "#ebdbb2", "#a89984", "#7c6f64", "#d3869b", "#504945", "#3c3836", "#504945", "#b8bb26",
            "#fabd2f", "#fb4934", "#83a598", "#fe8019", "#4a3f36",
        ],
    ),
    (
        "light",
        [
            "#1f1d2b", "#5f5b70", "#9793a6", "#6d4aff", "#cbc8d6", "#eceaf4", "#d9d3f5", "#187a45",
            "#8a6100", "#c0262d", "#1b63c4", "#b4532f", "#e2dcfa",
        ],
    ),
];

fn build(name: &str, values: &BTreeMap<String, String>, base: &Theme) -> Theme {
    let pick = |key: &str, fallback: Color| {
        values
            .get(key)
            .and_then(|v| v.parse().ok())
            .unwrap_or(fallback)
    };
    Theme {
        name: name.to_string(),
        text: pick("text", base.text),
        muted: pick("muted", base.muted),
        faint: pick("faint", base.faint),
        accent: pick("accent", base.accent),
        border: pick("border", base.border),
        popup: pick("popup", base.popup),
        popup_active: pick("popup_active", base.popup_active),
        green: pick("green", base.green),
        yellow: pick("yellow", base.yellow),
        red: pick("red", base.red),
        blue: pick("blue", base.blue),
        orange: pick("orange", base.orange),
        bubble: pick("bubble", base.bubble),
    }
}

fn blank() -> Theme {
    let r = Color::Reset;
    Theme {
        name: String::new(),
        text: r,
        muted: r,
        faint: r,
        accent: r,
        border: r,
        popup: r,
        popup_active: r,
        green: r,
        yellow: r,
        red: r,
        blue: r,
        orange: r,
        bubble: r,
    }
}

fn builtin(name: &str, colors: &[&str; 13]) -> Theme {
    let values = KEYS
        .iter()
        .zip(colors)
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    build(name, &values, &blank())
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        })
        .join("e3code")
}

/// Built-ins plus `themes/*.toml`. A user theme starts from `terminal` and may override a built-in.
pub fn load_all(dir: &Path) -> Vec<Theme> {
    let mut themes: Vec<Theme> = BUILTIN.iter().map(|(n, c)| builtin(n, c)).collect();
    let terminal = themes[1].clone();
    let Ok(entries) = std::fs::read_dir(dir.join("themes")) else {
        return themes;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.extension().is_none_or(|e| e != "toml") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(values) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| toml::from_str::<BTreeMap<String, String>>(&s).ok())
        else {
            continue;
        };
        let theme = build(name, &values, &terminal);
        match themes.iter().position(|t| t.name == name) {
            Some(at) => themes[at] = theme,
            None => themes.push(theme),
        }
    }
    themes
}

impl Theme {
    pub fn text(&self) -> Style {
        Style::new().fg(self.text)
    }
    pub fn muted(&self) -> Style {
        Style::new().fg(self.muted)
    }
    pub fn faint(&self) -> Style {
        Style::new().fg(self.faint)
    }
    pub fn accent(&self) -> Style {
        Style::new().fg(self.accent)
    }
    pub fn bold(&self) -> Style {
        self.text().add_modifier(Modifier::BOLD)
    }
    pub fn color(&self, color: Color) -> Style {
        Style::new().fg(color)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_colour_parses_and_user_themes_extend_terminal() {
        for (name, colors) in BUILTIN {
            for color in colors {
                assert!(color.parse::<Color>().is_ok(), "{name}: {color}");
            }
        }
        let dir = std::env::temp_dir().join(format!("e3-theme-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("themes")).unwrap();
        std::fs::write(dir.join("themes/mine.toml"), "accent = \"#ff0000\"\n").unwrap();
        let themes = load_all(&dir);
        let mine = themes.iter().find(|t| t.name == "mine").unwrap();
        assert_eq!(mine.accent, Color::Rgb(255, 0, 0));
        assert_eq!(mine.text, Color::Reset);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
