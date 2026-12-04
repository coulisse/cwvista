//! Command-line arguments and configuration file.

use crate::{callsign, transmit};
use serde::Deserialize;
use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;

pub const HELP: &str = "\
cwvista - decode Morse from continuous audio

Usage: cwvista [options]
  --config FILE         use a TOML file instead of all other options
  --device NAME         ALSA device for arecord (default: default)
  --output-device NAME  ALSA device for aplay (default: default)
  --stdin               read raw PCM from stdin instead of arecord
  --rate HZ             sample rate 8000..192000 Hz (default: 8000)
  --frequency HZ        CW tone 100..rate/4 Hz (default: 600)
  --threshold N         minimum threshold 0.0001..1 (default: 0.01)
  --wpm N               initial speed 5..60 (default: 20)
  --rigctld IP:PORT     enable Hamlib CAT through rigctld (CW and radio frequency)
  --status              show frequency, filter, level and WPM
  --callsigns           recognise callsigns and DXCC data with the CTY database
  --mycallsign CALL     exclude your own callsign from the CTY list
  --ollama              correct the text with a local Ollama
  --ollama-model M      Ollama model (default: qwen2.5:0.5b)
  --ollama-port N       local Ollama port 1..65535 (default: 11434)
  --ollama-prompt FILE  system prompt (default: ./ollama-prompt.md)
  --ollama-debug FILE   log requests and responses; requires --ollama
  -h, --help            show this help

Audio: mono, signed 16-bit little-endian PCM. Decoded text goes to stdout.
While capturing interactively: type and press Enter to transmit CW;
Page Up/Down +/-10 Hz, left/right arrows move the cursor, up/down browse the TX history;
Ctrl+N toggles NR.
Type /HELP in the TX field for the on-screen commands; // sends a leading /.
Audio transmission uses the last received WPM, or --wpm before any reception;
with --rigctld it uses the keyer and the speed set on the radio.
--callsigns needs an Internet connection and a terminal shared by stdout and stderr.
Ollama: temperature 0, top_p 0.1, repeat_penalty 1.2; overlapping windows
of 25..40 characters, or short blocks after 2 seconds of inactivity.
";

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Config {
    pub device: String,
    pub output_device: String,
    pub stdin: bool,
    pub rate: u32,
    pub frequency: f64,
    pub threshold: f64,
    pub wpm: f64,
    pub status: bool,
    pub callsigns: bool,
    pub mycallsign: Option<String>,
    pub ollama: bool,
    pub ollama_model: String,
    pub ollama_port: u16,
    pub ollama_prompt: PathBuf,
    pub ollama_debug: Option<PathBuf>,
    pub rigctld: Option<SocketAddr>,
    /// Transmit macros: keys `f1`..`f12`, text may contain `{MYCALL}`.
    pub macros: std::collections::BTreeMap<String, String>,
    #[serde(skip)]
    pub macro_texts: [Option<String>; 12],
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
            status: false,
            callsigns: false,
            mycallsign: None,
            ollama: false,
            ollama_model: "qwen2.5:0.5b".into(),
            ollama_port: 11434,
            ollama_prompt: PathBuf::from("ollama-prompt.md"),
            ollama_debug: None,
            rigctld: None,
            macros: Default::default(),
            macro_texts: Default::default(),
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
        return Err("--mycallsign: invalid base callsign".into());
    }
    callsign.make_ascii_uppercase();
    Ok(())
}

pub fn parse_args() -> Result<Option<Config>, String> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let mut config = if arguments.iter().any(|arg| arg == "--config") {
        if arguments.len() == 1 {
            return Err("--config requires a file path".into());
        }
        if arguments.len() != 2 || arguments[0] != "--config" || arguments[1].starts_with('-') {
            return Err("--config cannot be combined with any other argument".into());
        }
        let path = &arguments[1];
        let content = std::fs::read_to_string(path)
            .map_err(|error| format!("cannot read config file '{path}': {error}"))?;
        toml::from_str(&content)
            .map_err(|error| format!("invalid config file '{path}': {error}"))?
    } else {
        Config::default()
    };
    let using_config = arguments.first().is_some_and(|arg| arg == "--config");
    let mut args = if using_config { Vec::new() } else { arguments }.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--stdin" => config.stdin = true,
            "--status" => config.status = true,
            "--callsigns" => config.callsigns = true,
            "--ollama" => config.ollama = true,
            "--device" | "--output-device" | "--rate" | "--frequency" | "--threshold" | "--wpm"
            | "--ollama-model" | "--ollama-port" | "--ollama-prompt" | "--ollama-debug"
            | "--rigctld" | "--mycallsign" => {
                let value = args
                    .next()
                    .ok_or_else(|| format!("{arg}: valore mancante"))?;
                match arg.as_str() {
                    "--device" => config.device = value,
                    "--output-device" => config.output_device = value,
                    "--mycallsign" => {
                        let mut callsign = value;
                        normalize_mycallsign(&mut callsign)?;
                        config.mycallsign = Some(callsign);
                    }
                    "--ollama-model" => config.ollama_model = value,
                    "--ollama-prompt" => config.ollama_prompt = value.into(),
                    "--ollama-debug" => config.ollama_debug = Some(value.into()),
                    "--rigctld" => {
                        config.rigctld = Some(
                            value
                                .parse()
                                .map_err(|_| format!("{arg}: use a numeric IP:PORT"))?,
                        );
                    }
                    "--ollama-port" => {
                        config.ollama_port =
                            value.parse().map_err(|_| format!("{arg}: invalid value"))?
                    }
                    "--rate" => {
                        config.rate = value.parse().map_err(|_| format!("{arg}: invalid value"))?
                    }
                    "--frequency" => {
                        config.frequency =
                            value.parse().map_err(|_| format!("{arg}: invalid value"))?
                    }
                    "--threshold" => {
                        config.threshold =
                            value.parse().map_err(|_| format!("{arg}: invalid value"))?
                    }
                    "--wpm" => {
                        config.wpm = value.parse().map_err(|_| format!("{arg}: invalid value"))?
                    }
                    _ => unreachable!(),
                }
            }
            _ => return Err(format!("unknown option: {arg}")),
        }
    }
    // At least four samples per cycle and sufficient time resolution for CW.
    if !(8000..=192000).contains(&config.rate) {
        return Err("--rate must be between 8000 and 192000 Hz".into());
    }
    if !config.frequency.is_finite()
        || !(100.0..=config.rate as f64 / 4.0).contains(&config.frequency)
    {
        return Err("--frequency must be between 100 Hz and a quarter of the sample rate".into());
    }
    if !config.threshold.is_finite() || !(0.0001..=1.0).contains(&config.threshold) {
        return Err("--threshold must be between 0.0001 and 1".into());
    }
    if !config.wpm.is_finite() || !(5.0..=60.0).contains(&config.wpm) {
        return Err("--wpm must be between 5 and 60".into());
    }
    if config.device.is_empty() {
        return Err("--device cannot be empty".into());
    }
    if config.output_device.is_empty() {
        return Err("--output-device cannot be empty".into());
    }
    if let Some(callsign) = &mut config.mycallsign {
        normalize_mycallsign(callsign)?;
    }
    config.macro_texts = build_macros(&config.macros, config.mycallsign.as_deref())?;
    if config.ollama_model.is_empty() || config.ollama_port == 0 {
        return Err("invalid Ollama model or port".into());
    }
    if config.ollama_debug.is_some() && !config.ollama {
        return Err("--ollama-debug requires --ollama".into());
    }
    Ok(Some(config))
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
        assert!(config.stdin && config.status && config.callsigns && config.ollama);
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
