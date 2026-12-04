//! Command-line arguments and configuration file.

use crate::{callsign, transmit};
use serde::Deserialize;
use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;

pub const HELP: &str = "\
cwvista - decodifica Morse da audio continuo

Uso: cwvista [opzioni]
  --config FILE         usa un file TOML al posto di tutte le altre opzioni
  --device NOME         dispositivo ALSA per arecord (default: default)
  --output-device NOME  dispositivo ALSA per aplay (default: default)
  --stdin               legge PCM grezzo da stdin invece di arecord
  --rate HZ             campionamento 8000..192000 Hz (default: 8000)
  --frequency HZ        tono CW 100..rate/4 Hz (default: 600)
  --threshold N         soglia minima 0.0001..1 (default: 0.01)
  --wpm N               velocita iniziale 5..60 (default: 20)
  --rigctld IP:PORTA    abilita CAT Hamlib tramite rigctld (CW e frequenza radio)
  --status              mostra frequenza, filtro, livello e WPM
  --callsigns           riconosce nominativi e dati DXCC con database CTY
  --mycallsign CALL     esclude il proprio nominativo dalla lista CTY
  --ollama              corregge il testo con Ollama locale
  --ollama-model M      modello Ollama (default: qwen2.5:0.5b)
  --ollama-port N       porta locale Ollama 1..65535 (default: 11434)
  --ollama-prompt FILE  prompt di sistema (default: ./ollama-prompt.md)
  --ollama-debug FILE   registra richieste e risposte; richiede --ollama
  -h, --help            mostra questo aiuto

Audio: mono, PCM firmato 16 bit little-endian. Il testo decodificato va su stdout.
Durante la cattura interattiva: scrivere e premere Invio per trasmettere CW;
Pagina Su/Giu +/-10 Hz, frecce sinistra/destra cursore, su/giu cronologia TX;
Ctrl+N attiva/disattiva NR.
Digitare /HELP nel campo TX per i comandi della videata; // trasmette / iniziale.
La trasmissione audio usa l'ultimo WPM ricevuto, o --wpm prima della ricezione;
con --rigctld usa il keyer e la velocita impostata sulla radio.
--callsigns richiede una connessione Internet e un terminale condiviso per stdout e stderr.
Ollama: temperature 0, top_p 0.1, repeat_penalty 1.2; finestre sovrapposte
di 25..40 caratteri, oppure blocchi brevi dopo 2 secondi di inattivita.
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
            .ok_or_else(|| format!("macro '{key}': usare f1..f12"))?;
        if texts[number - 1].is_some() {
            return Err(format!("macro '{key}' duplicata"));
        }
        let expanded = if text.to_ascii_uppercase().contains("{MYCALL}") {
            let callsign = mycallsign
                .ok_or_else(|| format!("macro '{key}': {{MYCALL}} richiede mycallsign"))?;
            text.replace("{MYCALL}", callsign)
                .replace("{mycall}", callsign)
        } else {
            text.clone()
        };
        let normalized =
            transmit::normalize(&expanded).map_err(|error| format!("macro '{key}': {error}"))?;
        if normalized.len() > 512 {
            return Err(format!("macro '{key}': massimo 512 caratteri"));
        }
        texts[number - 1] = Some(normalized);
    }
    Ok(texts)
}

fn normalize_mycallsign(callsign: &mut str) -> Result<(), String> {
    if !callsign::plausible_base_callsign(callsign) {
        return Err("--mycallsign: nominativo base non valido".into());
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
                                .map_err(|_| format!("{arg}: usare IP:PORTA numerico"))?,
                        );
                    }
                    "--ollama-port" => {
                        config.ollama_port = value
                            .parse()
                            .map_err(|_| format!("{arg}: valore non valido"))?
                    }
                    "--rate" => {
                        config.rate = value
                            .parse()
                            .map_err(|_| format!("{arg}: valore non valido"))?
                    }
                    "--frequency" => {
                        config.frequency = value
                            .parse()
                            .map_err(|_| format!("{arg}: valore non valido"))?
                    }
                    "--threshold" => {
                        config.threshold = value
                            .parse()
                            .map_err(|_| format!("{arg}: valore non valido"))?
                    }
                    "--wpm" => {
                        config.wpm = value
                            .parse()
                            .map_err(|_| format!("{arg}: valore non valido"))?
                    }
                    _ => unreachable!(),
                }
            }
            _ => return Err(format!("opzione sconosciuta: {arg}")),
        }
    }
    // At least four samples per cycle and sufficient time resolution for CW.
    if !(8000..=192000).contains(&config.rate) {
        return Err("--rate deve essere tra 8000 e 192000 Hz".into());
    }
    if !config.frequency.is_finite()
        || !(100.0..=config.rate as f64 / 4.0).contains(&config.frequency)
    {
        return Err(
            "--frequency deve essere tra 100 Hz e un quarto della frequenza di campionamento"
                .into(),
        );
    }
    if !config.threshold.is_finite() || !(0.0001..=1.0).contains(&config.threshold) {
        return Err("--threshold deve essere tra 0.0001 e 1".into());
    }
    if !config.wpm.is_finite() || !(5.0..=60.0).contains(&config.wpm) {
        return Err("--wpm deve essere tra 5 e 60".into());
    }
    if config.device.is_empty() {
        return Err("--device non puo essere vuoto".into());
    }
    if config.output_device.is_empty() {
        return Err("--output-device non puo essere vuoto".into());
    }
    if let Some(callsign) = &mut config.mycallsign {
        normalize_mycallsign(callsign)?;
    }
    config.macro_texts = build_macros(&config.macros, config.mycallsign.as_deref())?;
    if config.ollama_model.is_empty() || config.ollama_port == 0 {
        return Err("modello o porta Ollama non validi".into());
    }
    if config.ollama_debug.is_some() && !config.ollama {
        return Err("--ollama-debug richiede --ollama".into());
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
