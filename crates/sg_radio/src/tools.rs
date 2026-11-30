//! Finding `mpv` (the player) and `yt-dlp` (links → tracks and streams).
//! A Dock launch imports the login shell's PATH first (`shell_env`); the
//! usual install places are tried after PATH all the same.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The oldest mpv with `--input-ipc-client=fd://` (0.33, 2020), which the
/// player's connection needs.
pub const MPV_MIN: (u32, u32) = (0, 33);

/// A program that answered `--version`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tool {
    pub program: PathBuf,
    /// `0.39.0`, `2025.10.22`.
    pub version: String,
}

/// Both programs, or why each one cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tools {
    pub mpv: Result<Tool, String>,
    pub ytdlp: Result<Tool, String>,
}

impl Tools {
    /// Looks for both side by side (`yt-dlp --version` starts Python: about
    /// half a second). Blocks: call it off the UI thread.
    pub fn locate() -> Self {
        let (mpv, ytdlp) = std::thread::scope(|scope| {
            let ytdlp = scope.spawn(|| find("yt-dlp", "SUPERGIT_YTDLP"));
            let mpv = find("mpv", "SUPERGIT_MPV").and_then(|tool| {
                if mpv_supported(&tool.version) {
                    Ok(tool)
                } else {
                    Err(format!(
                        "mpv {} is too old: the radio needs {}.{} or newer",
                        tool.version, MPV_MIN.0, MPV_MIN.1
                    ))
                }
            });
            let ytdlp = ytdlp
                .join()
                .unwrap_or_else(|_| Err("yt-dlp could not be checked".to_string()));
            (mpv, ytdlp)
        });
        Self { mpv, ytdlp }
    }

    /// Both are there.
    pub fn ready(&self) -> bool {
        self.mpv.is_ok() && self.ytdlp.is_ok()
    }

    /// The programs that are missing (or unusable), for an install hint.
    pub fn missing(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.mpv.is_err() {
            missing.push("mpv");
        }
        if self.ytdlp.is_err() {
            missing.push("yt-dlp");
        }
        missing
    }

    /// The command that installs what is missing, on this platform.
    pub fn install_hint(&self) -> Option<String> {
        let missing = self.missing();
        if missing.is_empty() {
            return None;
        }
        let names = missing.join(" ");
        Some(if cfg!(target_os = "macos") {
            format!("brew install {names}")
        } else {
            format!("sudo apt install {names} (or your distribution's packages)")
        })
    }
}

/// `name` from `env` (a path), PATH, then the usual install places: the
/// first that answers `--version`.
fn find(name: &str, env: &str) -> Result<Tool, String> {
    let mut problems = Vec::new();
    for program in candidates(name, env) {
        if !program.is_file() {
            continue;
        }
        match probe(&program) {
            Ok(version) => return Ok(Tool { program, version }),
            Err(error) => problems.push(format!("{} does not run: {error}", program.display())),
        }
    }
    match problems.into_iter().next() {
        Some(problem) => Err(problem),
        None => Err(format!("{name} was not found")),
    }
}

fn candidates(name: &str, env: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(path) = std::env::var_os(env) {
        out.push(PathBuf::from(path));
    }
    if let Some(path) = std::env::var_os("PATH") {
        out.extend(std::env::split_paths(&path).map(|dir| dir.join(name)));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if cfg!(target_os = "macos") {
        out.push(Path::new("/opt/homebrew/bin").join(name));
        out.push(Path::new("/opt/local/bin").join(name));
        if name == "mpv" {
            out.push("/Applications/mpv.app/Contents/MacOS/mpv".into());
        }
    } else {
        out.push(Path::new("/snap/bin").join(name));
    }
    if let Some(home) = home {
        // pipx and `pip install --user` (yt-dlp).
        out.push(home.join(".local/bin").join(name));
    }
    out.push(Path::new("/usr/local/bin").join(name));
    out.push(Path::new("/usr/bin").join(name));
    let mut seen = std::collections::HashSet::new();
    out.retain(|path| seen.insert(path.clone()));
    out
}

fn probe(program: &Path) -> Result<String, String> {
    let out = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        return Err(format!("{} {}", out.status, line.trim()));
    }
    version(&text).ok_or_else(|| format!("unexpected `--version` output: {}", text.trim()))
}

/// The version in `--version`'s first line: `mpv v0.39.0 Copyright…` →
/// `0.39.0`, `2025.10.22` → itself.
pub fn version(text: &str) -> Option<String> {
    let line = text.lines().find(|line| !line.trim().is_empty())?;
    line.split_whitespace()
        .map(|word| word.strip_prefix('v').unwrap_or(word))
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))
        .map(str::to_string)
}

/// mpv `0.33` or newer (a development build's `0.39.0-123-gabc` too).
pub fn mpv_supported(version: &str) -> bool {
    let mut parts = version
        .split(|c: char| !c.is_ascii_digit())
        .map(|part| part.parse::<u32>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(major), Some(minor)) => (major, minor) >= MPV_MIN,
        // A version scheme we do not know: let it try.
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(
            version("mpv v0.39.0 Copyright © 2000-2024 mpv/MPlayer/mplayer2 projects\n built on"),
            Some("0.39.0".into())
        );
        assert_eq!(version("mpv 0.34.1\n"), Some("0.34.1".into()));
        assert_eq!(version("2025.10.22\n"), Some("2025.10.22".into()));
        assert_eq!(version("\n"), None);
        assert_eq!(version("mpv git"), None);
    }

    #[test]
    fn mpv_needs_ipc_clients() {
        assert!(mpv_supported("0.39.0"));
        assert!(mpv_supported("0.33.0"));
        assert!(mpv_supported("0.40.0-123-gabcdef"));
        assert!(mpv_supported("1.0"));
        assert!(!mpv_supported("0.32.0"));
        assert!(mpv_supported("git-abcdef"));
    }

    #[test]
    fn hints_name_what_is_missing() {
        let tool = Tool {
            program: "/bin/mpv".into(),
            version: "0.39.0".into(),
        };
        let tools = Tools {
            mpv: Ok(tool.clone()),
            ytdlp: Err("yt-dlp was not found".into()),
        };
        assert!(!tools.ready());
        assert_eq!(tools.missing(), ["yt-dlp"]);
        assert!(tools.install_hint().unwrap().contains("install yt-dlp"));
        let tools = Tools {
            mpv: Ok(tool.clone()),
            ytdlp: Ok(tool),
        };
        assert!(tools.ready());
        assert_eq!(tools.install_hint(), None);
    }
}
