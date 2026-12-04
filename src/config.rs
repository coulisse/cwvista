//! Command-line arguments and configuration file.

use crate::{callsign, transmit};
use serde::{Deserialize, Serialize};
use std::env;
use std::io::{self, IsTerminal};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

pub const HELP: &str = "\
cwvista - decode Morse from continuous audio

Usage: cwvista [--config FILE]
       cwvista --help

  --config FILE  read the settings from this TOML file
  -h, --help     show this help

Without arguments the settings come from ~/.config/cwvista/cwvista.toml
(or $XDG_CONFIG_HOME/cwvista/cwvista.toml). If the file is missing or has no
callsign, a settings screen opens first; type /settings later to edit it.
Every setting lives in that file; see the README for the list of keys.

Audio: mono, signed 16-bit little-endian PCM. Decoded text goes to stdout.
While running: type and press Enter to transmit CW; Page Up/Down tune +/-10 Hz,
left/right arrows move the cursor, up/down browse the TX history, Ctrl+N toggles NR.
Type / in the TX field to list the commands (/help, /settings, /quit ...);
// sends a leading /.
check-callsign needs an Internet connection and a terminal shared by stdout and stderr.
Ollama: temperature 0, top_p 0.1, repeat_penalty 1.2; overlapping windows
of 25..40 characters, or short blocks after 2 seconds of inactivity.
";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Config {
    pub device: String,
    pub output_device: String,
    pub stdin: bool,
    pub rate: u32,
    pub frequency: f64,
    pub threshold: f64,
    pub wpm: f64,
    /// Obsolete: the status bar is always shown. Still accepted in old files.
    #[serde(default, rename = "status", skip_serializing)]
    pub _status: Option<bool>,
    #[serde(alias = "callsigns")]
    pub check_callsign: bool,
    pub mycallsign: Option<String>,
    pub ollama: bool,
    pub ollama_model: String,
    pub ollama_port: u16,
    pub ollama_prompt: PathBuf,
    pub ollama_debug: Option<PathBuf>,
    pub rigctld: Option<SocketAddr>,
    /// Where the CTY callsign database is downloaded from (HTTPS only).
    pub cty_url: String,
    /// Transmit macros: keys `f1`..`f12`, text may contain `{MYCALL}`.
    pub macros: std::collections::BTreeMap<String, String>,
    #[serde(skip)]
    pub macro_texts: [Option<String>; 12],
    /// The configuration file this was loaded from, or will be saved to.
    #[serde(skip)]
    pub path: Option<PathBuf>,
    /// True when the settings screen must be shown before starting.
    #[serde(skip)]
    pub needs_setup: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            device: "default".into(),
            output_device: "default".into(),
            stdin: false,
            rate: 8000,
            frequency: 600.0,
            threshold: 0.01,
            wpm: 20.0,
            _status: None,
            check_callsign: false,
            mycallsign: None,
            ollama: false,
            ollama_model: "qwen2.5:7b".into(),
            ollama_port: 11434,
            ollama_prompt: PathBuf::from("ollama-prompt.md"),
            ollama_debug: None,
            rigctld: None,
            cty_url: callsign::DEFAULT_URL.into(),
            macros: Default::default(),
            macro_texts: Default::default(),
            path: None,
            needs_setup: false,
        }
    }
}

/// Validate `[macros]` and expand `{MYCALL}`; returns the texts indexed by F1..F12.
fn build_macros(
    macros: &std::collections::BTreeMap<String, String>,
    mycallsign: Option<&str>,
) -> Result<[Option<String>; 12], String> {
    let mut texts: [Option<String>; 12] = Default::default();
    for (key, text) in macros {
        let number = key
            .to_ascii_lowercase()
            .strip_prefix('f')
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|n| (1..=12).contains(n))
            .ok_or_else(|| format!("macro '{key}': use f1..f12"))?;
        if texts[number - 1].is_some() {
            return Err(format!("macro '{key}' duplicated"));
        }
        let expanded = if text.to_ascii_uppercase().contains("{MYCALL}") {
            let callsign = mycallsign
                .ok_or_else(|| format!("macro '{key}': {{MYCALL}} requires mycallsign"))?;
            text.replace("{MYCALL}", callsign)
                .replace("{mycall}", callsign)
        } else {
            text.clone()
        };
        let normalized =
            transmit::normalize(&expanded).map_err(|error| format!("macro '{key}': {error}"))?;
        if normalized.len() > 512 {
            return Err(format!("macro '{key}': at most 512 characters"));
        }
        texts[number - 1] = Some(normalized);
    }
    Ok(texts)
}

fn normalize_mycallsign(callsign: &mut str) -> Result<(), String> {
    if !callsign::plausible_base_callsign(callsign) {
        return Err("mycallsign: invalid base callsign".into());
    }
    callsign.make_ascii_uppercase();
    Ok(())
}

/// True when both the keyboard and the screen are the user's terminal.
pub fn interactive_terminal() -> bool {
    io::stdin().is_terminal() && crate::terminal::shared_terminal()
}

/// Default location of the configuration file.
pub fn default_path() -> Option<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|path| Path::new(path).is_absolute())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("cwvista").join("cwvista.toml"))
}

/// Reads the configuration file. In an interactive terminal a missing, empty
/// or incomplete file (no callsign) asks for the settings screen instead of failing.
fn load_file(path: &Path, interactive: bool) -> Result<Config, String> {
    let setup = |path: &Path| Config {
        path: Some(path.to_owned()),
        needs_setup: true,
        ..Config::default()
    };
    match std::fs::read_to_string(path) {
        Ok(content) if content.trim().is_empty() && interactive => Ok(setup(path)),
        Ok(content) => {
            let mut config: Config = toml::from_str(&content)
                .map_err(|error| format!("invalid config file '{}': {error}", path.display()))?;
            config.needs_setup = interactive && config.mycallsign.is_none();
            config.path = Some(path.to_owned());
            Ok(config)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound && interactive => Ok(setup(path)),
        Err(error) => Err(format!(
            "cannot read config file '{}': {error}",
            path.display()
        )),
    }
}

pub fn parse_args() -> Result<Option<Config>, String> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let interactive = interactive_terminal();
    let config = match arguments.as_slice() {
        [] => match default_path() {
            Some(path) if interactive || path.exists() => load_file(&path, interactive)?,
            _ => Config::default(),
        },
        [flag] if flag == "-h" || flag == "--help" => return Ok(None),
        [flag] if flag == "--config" => return Err("--config requires a file path".into()),
        [flag, path] if flag == "--config" && !path.starts_with('-') => {
            load_file(Path::new(path), interactive)?
        }
        _ if arguments.iter().any(|arg| arg == "--config") => {
            return Err("--config cannot be combined with any other argument".into());
        }
        [other, ..] => {
            return Err(format!(
                "unknown option: {other} (only --config FILE and --help exist; \
                 everything else is set in the configuration file)"
            ));
        }
    };
    finish(config).map(Some)
}

/// Validates a configuration and expands its macros.
pub fn finish(mut config: Config) -> Result<Config, String> {
    // At least four samples per cycle and sufficient time resolution for CW.
    if !(8000..=192000).contains(&config.rate) {
        return Err("rate must be between 8000 and 192000 Hz".into());
    }
    if !config.frequency.is_finite()
        || !(100.0..=config.rate as f64 / 4.0).contains(&config.frequency)
    {
        return Err("frequency must be between 100 Hz and a quarter of the sample rate".into());
    }
    if !config.threshold.is_finite() || !(0.0001..=1.0).contains(&config.threshold) {
        return Err("threshold must be between 0.0001 and 1".into());
    }
    if !config.wpm.is_finite() || !(5.0..=60.0).contains(&config.wpm) {
        return Err("wpm must be between 5 and 60".into());
    }
    if config.device.is_empty() {
        return Err("device cannot be empty".into());
    }
    if config.output_device.is_empty() {
        return Err("output-device cannot be empty".into());
    }
    if let Some(callsign) = &mut config.mycallsign {
        normalize_mycallsign(callsign)?;
    }
    config.macro_texts = build_macros(&config.macros, config.mycallsign.as_deref())?;
    if config.ollama_model.is_empty() || config.ollama_port == 0 {
        return Err("invalid Ollama model or port".into());
    }
    if config.ollama_debug.is_some() && !config.ollama {
        return Err("ollama-debug requires ollama".into());
    }
    if config.check_callsign
        && (!config.cty_url.starts_with("https://") || config.cty_url.contains(char::is_whitespace))
    {
        return Err("cty-url is required with check-callsign and must be an https:// URL".into());
    }
    if config.ollama && config.ollama_prompt.as_os_str().is_empty() {
        return Err("ollama-prompt is required with ollama".into());
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_config_supports_all_runtime_options() {
        let config: Config = toml::from_str(
            r#"
device = "hw:1,0"
output-device = "hw:2,0"
stdin = true
rate = 48000
frequency = 700
threshold = 0.02
wpm = 25
status = true
callsigns = true
mycallsign = "IZ1ABC"
ollama = true
ollama-model = "qwen2.5:7b"
ollama-port = 11435
ollama-prompt = "prompt.md"
ollama-debug = "debug.log"
rigctld = "127.0.0.1:4532"
"#,
        )
        .unwrap();
        assert_eq!(config.device, "hw:1,0");
        assert_eq!(config.output_device, "hw:2,0");
        assert!(
            config.stdin && config._status == Some(true) && config.check_callsign && config.ollama
        );
        assert_eq!(config.rate, 48000);
        assert_eq!(config.frequency, 700.0);
        assert_eq!(config.threshold, 0.02);
        assert_eq!(config.wpm, 25.0);
        assert_eq!(config.mycallsign.as_deref(), Some("IZ1ABC"));
        assert_eq!(config.ollama_model, "qwen2.5:7b");
        assert_eq!(config.ollama_port, 11435);
        assert_eq!(config.ollama_prompt, PathBuf::from("prompt.md"));
        assert_eq!(config.ollama_debug, Some(PathBuf::from("debug.log")));
        assert_eq!(config.rigctld, Some("127.0.0.1:4532".parse().unwrap()));
    }

    #[test]
    fn macros_expand_mycallsign_and_validate_keys() {
        let map = |items: &[(&str, &str)]| -> std::collections::BTreeMap<String, String> {
            items
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let texts = build_macros(
            &map(&[
                ("f1", "cq cq de {MYCALL} {MYCALL} k"),
                ("F12", "73 de {mycall} sk"),
            ]),
            Some("IZ1ABC"),
        )
        .unwrap();
        assert_eq!(texts[0].as_deref(), Some("CQ CQ DE IZ1ABC IZ1ABC K"));
        assert_eq!(texts[11].as_deref(), Some("73 DE IZ1ABC SK"));
        assert!(texts[1].is_none());
        assert!(build_macros(&map(&[("f1", "{MYCALL}")]), None).is_err());
        assert!(build_macros(&map(&[("f13", "CQ")]), None).is_err());
        assert!(build_macros(&map(&[("f0", "CQ")]), None).is_err());
        assert!(build_macros(&map(&[("x1", "CQ")]), None).is_err());
        assert!(build_macros(&map(&[("f2", "CQ \u{e8}")]), None).is_err());
        assert!(build_macros(&map(&[("f1", "A"), ("F1", "B")]), None).is_err());
    }

    #[test]
    fn macros_load_from_the_toml_config() {
        let config: Config =
            toml::from_str("mycallsign = \"IZ1ABC\"\n[macros]\nf1 = \"CQ DE {MYCALL} K\"\n")
                .unwrap();
        let texts = build_macros(&config.macros, config.mycallsign.as_deref()).unwrap();
        assert_eq!(texts[0].as_deref(), Some("CQ DE IZ1ABC K"));
    }
}
