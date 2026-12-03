mod callsign;
mod correction;
mod decoder;
mod rig;
mod terminal;
mod transmit;
mod tuning;

use correction::{Corrector, Job, Phase, Reply, Status};
use decoder::{Decoded, Decoder, Detector};
use serde::Deserialize;
use std::env;
use std::fs::OpenOptions;
use std::io::{self, IsTerminal, Read, Write};
use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Jobs waiting for Ollama beyond which new text skips correction.
const MAX_PENDING_JOBS: usize = 8;

const HELP: &str = "\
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
struct Config {
    device: String,
    output_device: String,
    stdin: bool,
    rate: u32,
    frequency: f64,
    threshold: f64,
    wpm: f64,
    status: bool,
    callsigns: bool,
    mycallsign: Option<String>,
    ollama: bool,
    ollama_model: String,
    ollama_port: u16,
    ollama_prompt: PathBuf,
    ollama_debug: Option<PathBuf>,
    rigctld: Option<SocketAddr>,
    /// Transmit macros: keys `f1`..`f12`, text may contain `{MYCALL}`.
    macros: std::collections::BTreeMap<String, String>,
    #[serde(skip)]
    macro_texts: [Option<String>; 12],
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
            text.replace("{MYCALL}", callsign).replace("{mycall}", callsign)
        } else {
            text.clone()
        };
        let normalized = transmit::normalize(&expanded)
            .map_err(|error| format!("macro '{key}': {error}"))?;
        if normalized.len() > 512 {
            return Err(format!("macro '{key}': massimo 512 caratteri"));
        }
        texts[number - 1] = Some(normalized);
    }
    Ok(texts)
}

fn normalize_mycallsign(callsign: &mut String) -> Result<(), String> {
    if !callsign::plausible_base_callsign(callsign) {
        return Err("--mycallsign: nominativo base non valido".into());
    }
    callsign.make_ascii_uppercase();
    Ok(())
}

fn parse_args() -> Result<Option<Config>, String> {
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
                            value.parse().map_err(|_| format!("{arg}: usare IP:PORTA numerico"))?,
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

enum OutputEvent {
    Received(Decoded),
    Pause,
    Boundary(mpsc::Sender<()>),
    TransmitStart(String),
    Transmitted(char),
    TransmitEnd,
}

struct SignalSampler {
    since: Instant,
    total: f64,
    count: usize,
    samples: Vec<(Instant, f64)>,
}

impl SignalSampler {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            total: 0.0,
            count: 0,
            samples: Vec::new(),
        }
    }

    fn record(&mut self, now: Instant, level: f64) {
        self.total += level;
        self.count += 1;
        if now.duration_since(self.since) >= terminal::SIGNAL_INTERVAL {
            self.samples.push((now, self.total / self.count as f64));
            self.since = now;
            self.total = 0.0;
            self.count = 0;
        }
    }
}

struct Transmission {
    requests: Receiver<String>,
    busy: Arc<AtomicBool>,
    /// Set by the Esc key to interrupt the running transmission.
    abort: Arc<AtomicBool>,
    wpm: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
}

/// Words that normally close a transmission: K, KN, AR (+) and SK (>).
fn ends_over(word: &str) -> bool {
    matches!(word, "K" | "(" | "+" | ">")
}

fn decode_audio(
    mut input: impl Read,
    config: &Config,
    decoded: &SyncSender<OutputEvent>,
    levels: &SyncSender<(f64, bool)>,
    stop: &AtomicBool,
    controls: (&AtomicU64, &AtomicBool),
    transmission: Option<Transmission>,
) -> io::Result<()> {
    let (frequency, noise_filter) = controls;
    let block_size = (config.rate as usize * 4) / 1000;
    let mut detector = Detector::new(config.rate, config.frequency, config.threshold);
    let mut decoder = Decoder::new(config.wpm);
    let mut bytes = vec![0u8; block_size * 2];
    let mut samples = vec![0i16; block_size];
    let mut samples_read = 0u64;
    let mut last_tone_sample = 0u64;
    let mut received_since_pause = false;
    let mut word = String::new();
    let mut current_frequency = config.frequency;
    let mut transmitter: Option<thread::JoinHandle<io::Result<()>>> = None;
    'audio: loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let mut count = 0;
        while count < bytes.len() {
            match input.read(&mut bytes[count..]) {
                Ok(0) => break,
                Ok(n) => count += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
            if stop.load(Ordering::Relaxed) {
                break 'audio;
            }
        }
        if count % 2 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "PCM incompleto: ultimo campione troncato",
            ));
        }
        if count == 0 {
            break;
        }
        if let Some(tx) = &transmission {
            if transmitter
                .as_ref()
                .is_some_and(|thread| thread.is_finished())
            {
                transmitter
                    .take()
                    .unwrap()
                    .join()
                    .map_err(|_| io::Error::other("thread trasmissione interrotto"))??;
                tx.busy.store(false, Ordering::SeqCst);
                detector = Detector::new(config.rate, current_frequency, config.threshold);
                decoder = Decoder::new(f64::from(tx.wpm.load(Ordering::Relaxed)).max(1.0));
                samples_read = 0;
                last_tone_sample = 0;
                received_since_pause = false;
                continue;
            }
            if transmitter.is_some() {
                continue;
            }
            if let Ok(text) = tx.requests.try_recv() {
                for item in decoder.finish(samples_read as f64 / config.rate as f64) {
                    decoded
                        .send(OutputEvent::Received(item))
                        .map_err(|_| io::Error::other("thread output terminato"))?;
                }
                let events = decoded.clone();
                let global_stop = Arc::clone(&tx.stop);
                let abort = Arc::clone(&tx.abort);
                let wpm = Arc::clone(&tx.wpm);
                let freq = f64::from_bits(frequency.load(Ordering::Relaxed));
                let rate = config.rate;
                let device = config.output_device.clone();
                let rig = config.rigctld.map(rig::Rig::new);
                transmitter = Some(thread::spawn(move || {
                    let (ack_tx, ack_rx) = mpsc::channel();
                    events
                        .send(OutputEvent::Boundary(ack_tx))
                        .map_err(|_| io::Error::other("thread output terminato"))?;
                    loop {
                        if global_stop.load(Ordering::Relaxed) || abort.load(Ordering::Relaxed) {
                            events
                                .send(OutputEvent::TransmitEnd)
                                .map_err(|_| io::Error::other("thread output terminato"))?;
                            return Ok(());
                        }
                        match ack_rx.recv_timeout(Duration::from_millis(100)) {
                            Ok(()) => break,
                            Err(RecvTimeoutError::Timeout) => continue,
                            Err(RecvTimeoutError::Disconnected) => {
                                return Err(io::Error::other("thread output terminato"))
                            }
                        }
                    }
                    events
                        .send(OutputEvent::TransmitStart(text.clone()))
                        .map_err(|_| io::Error::other("thread output terminato"))?;
                    let mut on_character = |c| {
                        events
                            .send(OutputEvent::Transmitted(c))
                            .map_err(|_| io::Error::other("thread output terminato"))
                    };
                    // The transmitters watch one flag: raised by Esc or by shutdown.
                    let stop = Arc::new(AtomicBool::new(false));
                    let finished = Arc::new(AtomicBool::new(false));
                    let watcher = {
                        let (stop, finished) = (Arc::clone(&stop), Arc::clone(&finished));
                        let (global_stop, abort) = (Arc::clone(&global_stop), Arc::clone(&abort));
                        thread::spawn(move || {
                            while !finished.load(Ordering::Relaxed) {
                                if global_stop.load(Ordering::Relaxed)
                                    || abort.load(Ordering::Relaxed)
                                {
                                    stop.store(true, Ordering::Relaxed);
                                    break;
                                }
                                thread::sleep(Duration::from_millis(5));
                            }
                        })
                    };
                    let result = if let Some(rig) = rig {
                        rig.transmit(&text, &stop, &mut on_character)
                    } else {
                        transmit::transmit(
                            &text, freq, wpm.load(Ordering::Relaxed), rate, &device, &stop,
                            on_character,
                        )
                    };
                    finished.store(true, Ordering::Relaxed);
                    let _ = watcher.join();
                    match result {
                        // Interrupted by Esc: end cleanly, the program keeps running.
                        Err(error)
                            if error.kind() == io::ErrorKind::Interrupted
                                && abort.load(Ordering::Relaxed)
                                && !global_stop.load(Ordering::Relaxed) => {}
                        other => other?,
                    }
                    events
                        .send(OutputEvent::TransmitEnd)
                        .map_err(|_| io::Error::other("thread output terminato"))
                }));
                continue;
            }
        }
        bytes[count..].fill(0);
        for (sample, pair) in samples.iter_mut().zip(bytes.chunks_exact(2)) {
            *sample = i16::from_le_bytes([pair[0], pair[1]]);
        }
        samples_read += (count / 2) as u64;
        let target = f64::from_bits(frequency.load(Ordering::Relaxed));
        if target != current_frequency {
            detector.set_frequency(target);
            current_frequency = target;
        }
        detector.set_noise_filter(noise_filter.load(Ordering::Relaxed));
        let (magnitude, tone) = detector.process(&samples);
        if tone {
            last_tone_sample = samples_read;
        }
        match levels.try_send((magnitude, tone)) {
            Ok(()) | Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => {
                return Err(io::Error::other("thread livello terminato"))
            }
        }
        for item in decoder.update(tone, samples_read as f64 / config.rate as f64) {
            received_since_pause = true;
            let end_of_over = item.character == ' ' && ends_over(&word);
            if item.character == ' ' {
                word.clear();
            } else {
                word.push(item.character);
            }
            decoded
                .send(OutputEvent::Received(item))
                .map_err(|_| io::Error::other("thread output terminato"))?;
            if end_of_over {
                decoded
                    .send(OutputEvent::Pause)
                    .map_err(|_| io::Error::other("thread output terminato"))?;
                received_since_pause = false;
            }
        }
        if !tone
            && received_since_pause
            && samples_read.saturating_sub(last_tone_sample) >= u64::from(config.rate) * 2
        {
            decoded
                .send(OutputEvent::Pause)
                .map_err(|_| io::Error::other("thread output terminato"))?;
            received_since_pause = false;
        }
        if count < bytes.len() {
            break;
        }
    }
    if let Some(worker) = transmitter {
        if let Some(tx) = &transmission {
            tx.stop.store(true, Ordering::Relaxed);
        }
        let result = worker
            .join()
            .map_err(|_| io::Error::other("thread trasmissione interrotto"))?;
        if let Err(error) = result {
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        return Ok(());
    }
    if stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    for item in decoder.finish(samples_read as f64 / config.rate as f64) {
        decoded
            .send(OutputEvent::Received(item))
            .map_err(|_| io::Error::other("thread output terminato"))?;
    }
    Ok(())
}

struct StoppableReader<'a, R> {
    input: R,
    stop: &'a AtomicBool,
}

impl<R: Read + AsRawFd> Read for StoppableReader<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let mut descriptor = libc::pollfd {
            fd: self.input.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Ok(0);
            }
            let result = unsafe { libc::poll(&mut descriptor, 1, 100) };
            if result < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if descriptor.revents & libc::POLLNVAL != 0 {
                return Err(io::Error::other("descrittore audio non valido"));
            }
            if descriptor.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                return self.input.read(bytes);
            }
        }
    }
}

fn capture(
    config: Config,
    decoded: SyncSender<OutputEvent>,
    levels: SyncSender<(f64, bool)>,
    stop: Arc<AtomicBool>,
    frequency: Arc<AtomicU64>,
    noise_filter: Arc<AtomicBool>,
    transmission: Option<Transmission>,
) -> io::Result<()> {
    if config.stdin {
        return decode_audio(
            StoppableReader {
                input: io::stdin().lock(),
                stop: &stop,
            },
            &config,
            &decoded,
            &levels,
            &stop,
            (&frequency, &noise_filter),
            transmission,
        );
    }
    let mut child = Command::new("arecord")
        .args([
            "-q",
            "-D",
            &config.device,
            "-t",
            "raw",
            "-f",
            "S16_LE",
            "-c",
            "1",
            "-r",
        ])
        .arg(config.rate.to_string())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| io::Error::new(e.kind(), format!("impossibile avviare arecord: {e}")))?;
    let result = decode_audio(
        StoppableReader {
            input: child.stdout.take().expect("stdout configurato"),
            stop: &stop,
        },
        &config,
        &decoded,
        &levels,
        &stop,
        (&frequency, &noise_filter),
        transmission,
    );
    if result.is_err() {
        stop.store(true, Ordering::Relaxed);
    }
    if (result.is_err() || stop.load(Ordering::Relaxed)) && child.try_wait()?.is_none() {
        if let Err(error) = child.kill() {
            if child.try_wait()?.is_none() {
                return Err(error);
            }
        }
    }
    let status = child.wait()?;
    result?;
    if !status.success() && !stop.load(Ordering::Relaxed) {
        return Err(io::Error::other(format!("arecord terminato con {status}")));
    }
    Ok(())
}

type DisplayHandle = Arc<Mutex<terminal::Display>>;

fn write_character(
    item: Decoded,
    display: &Option<DisplayHandle>,
    wpm: &AtomicU32,
) -> io::Result<()> {
    if let Some(display) = display {
        display
            .lock()
            .map_err(|_| io::Error::other("blocco output danneggiato"))?
            .character(item.character, item.wpm)?;
    } else {
        let stdout = io::stdout();
        let mut stdout = stdout.lock();
        write!(stdout, "{}", item.character)?;
        stdout.flush()?;
    }
    wpm.store(item.wpm, Ordering::Relaxed);
    Ok(())
}

fn apply_reply(reply: Reply, display: &Option<DisplayHandle>) -> io::Result<()> {
    if let Some(display) = display {
        let mut display = display
            .lock()
            .map_err(|_| io::Error::other("blocco output danneggiato"))?;
        if reply.warning.is_some() {
            display.uncorrected(reply.start, reply.end)
        } else {
            display.replace(reply.start, reply.end, &reply.text)
        }
    } else {
        let stdout = io::stdout();
        let mut stdout = stdout.lock();
        write!(stdout, "{}", reply.text)?;
        stdout.flush()
    }
}

fn transmit_event(event: OutputEvent, display: &Option<DisplayHandle>) -> io::Result<()> {
    let display = display
        .as_ref()
        .ok_or_else(|| io::Error::other("terminale TX non disponibile"))?;
    let mut display = display
        .lock()
        .map_err(|_| io::Error::other("blocco output danneggiato"))?;
    match event {
        OutputEvent::TransmitStart(message) => display.transmit_start(&message),
        OutputEvent::Transmitted(character) => display.transmitted(character),
        OutputEvent::TransmitEnd => display.transmit_end(),
        _ => unreachable!(),
    }
}

fn submit(
    jobs: &mpsc::Sender<Job>,
    text: &mut String,
    start: &mut u64,
    previous: &mut String,
    flush: bool,
    bypass: bool,
    display: &Option<DisplayHandle>,
) -> io::Result<bool> {
    let Some((window_chars, commit_chars)) = window_bounds(text, flush) else {
        return Ok(false);
    };
    let window: String = text.chars().take(window_chars).collect();
    let is_request = !window.trim().is_empty();
    let context: String = if flush && is_request {
        let chars: Vec<char> = previous.chars().collect();
        let mut start = chars
            .len()
            .saturating_sub(40usize.saturating_sub(window_chars));
        if start > 0 && !chars[start - 1].is_whitespace() {
            start = chars[start..]
                .iter()
                .position(|character| character.is_whitespace())
                .map_or(chars.len(), |offset| start + offset + 1);
        }
        chars[start..].iter().collect()
    } else {
        String::new()
    };
    let end = *start + commit_chars as u64;
    let window_end = *start + window_chars as u64;
    let job = Job {
        start: *start,
        end,
        text: format!("{context}{window}"),
        context_chars: context.chars().count(),
        commit_chars,
        bypass: bypass && is_request,
    };
    let is_request = is_request && !bypass;
    jobs.send(job)
        .map_err(|_| io::Error::other("thread Ollama terminato"))?;
    if is_request {
        if let Some(display) = display {
            display
                .lock()
                .map_err(|_| io::Error::other("blocco output danneggiato"))?
                .pending(*start, window_end)?;
        }
    }
    let byte_end = text
        .char_indices()
        .nth(commit_chars)
        .map_or(text.len(), |(index, _)| index);
    if flush {
        previous.clear();
    } else {
        *previous = window.chars().take(commit_chars).collect();
    }
    text.drain(..byte_end);
    *start = end;
    Ok(true)
}

fn window_bounds(text: &str, flush: bool) -> Option<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return None;
    }
    if flush {
        return Some((chars.len(), chars.len()));
    }
    if chars.len() < 32 {
        return None;
    }
    let limit = chars.len().min(40);
    let window_end = (25..=limit)
        .rev()
        .find(|&end| {
            chars[end - 1].is_whitespace()
                && chars[..end]
                    .iter()
                    .collect::<String>()
                    .trim()
                    .chars()
                    .count()
                    >= 25
        })
        .or_else(|| (limit == 40).then_some(40))?;
    let midpoint = window_end / 2;
    let commit = (window_end / 4..=midpoint)
        .rev()
        .find(|&end| chars[end - 1].is_whitespace())
        .unwrap_or(midpoint);
    Some((window_end, commit))
}

fn report_ollama_status(
    status: Status,
    display: &Option<DisplayHandle>,
    log_status: bool,
    error_detail: Option<&str>,
) -> io::Result<()> {
    if let Some(display) = display {
        display
            .lock()
            .map_err(|_| io::Error::other("blocco output danneggiato"))?
            .ollama_status(status)
    } else if status.phase == Phase::Incomplete {
        writeln!(
            io::stderr().lock(),
            "cwvista: risposta Ollama incompleta; testo originale conservato"
        )
    } else if status.phase == Phase::Invalid {
        writeln!(
            io::stderr().lock(),
            "cwvista: correzione Ollama non valida; testo originale conservato"
        )
    } else if let Some(error) = error_detail {
        writeln!(io::stderr().lock(), "cwvista: {error}; testo originale conservato")
    } else if log_status && status.phase == Phase::Working {
        writeln!(io::stderr().lock(), "AI: elaborazione")
    } else {
        Ok(())
    }
}

fn correcting_output(
    decoded: Receiver<OutputEvent>,
    display: Option<DisplayHandle>,
    wpm: Arc<AtomicU32>,
    mut corrector: Corrector,
    log_status: bool,
    stop: Arc<AtomicBool>,
) -> io::Result<()> {
    let (jobs, job_rx) = mpsc::channel::<Job>();
    let (reply_tx, replies) = mpsc::channel::<io::Result<Reply>>();
    let worker_display = display.clone();
    let worker = thread::spawn(move || {
        let mut status = Status::new();
        if let Err(error) = report_ollama_status(status, &worker_display, log_status, None) {
            let _ = reply_tx.send(Err(error));
            return;
        }
        for job in job_rx {
            let is_request = !job.text.trim().is_empty() && !job.is_noise_only() && !job.bypass;
            if job.bypass {
                // Overloaded: red dot, keep the original text, do not fail.
                status.phase = Phase::Error;
                if let Err(error) = report_ollama_status(
                    status,
                    &worker_display,
                    log_status,
                    Some("Ollama troppo lento: correzione saltata"),
                ) {
                    let _ = reply_tx.send(Err(error));
                    break;
                }
            }
            if is_request {
                status.phase = Phase::Working;
                if let Err(error) = report_ollama_status(status, &worker_display, log_status, None) {
                    let _ = reply_tx.send(Err(error));
                    break;
                }
            }
            let mut reply = corrector.correct(job);
            if is_request {
                let mut error_detail = None;
                match &reply {
                    Ok(reply) => {
                        status.phase = match reply.warning.as_ref() {
                            Some(correction::ResponseWarning::Incomplete) => Phase::Incomplete,
                            Some(correction::ResponseWarning::Invalid) => Phase::Invalid,
                            Some(correction::ResponseWarning::Error(error)) => {
                                error_detail = Some(error.as_str());
                                Phase::Error
                            }
                            None => Phase::Ready,
                        };
                    }
                    Err(_) => status.phase = Phase::Error,
                }
                if let Err(error) =
                    report_ollama_status(status, &worker_display, log_status, error_detail)
                {
                    reply = Err(error);
                }
            }
            let failed = reply.is_err();
            if reply_tx.send(reply).is_err() || failed {
                break;
            }
        }
    });
    let mut buffer = String::new();
    let mut start = 0;
    let mut previous = String::new();
    let mut pending = 0usize;
    let mut last_character = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        while let Ok(reply) = replies.try_recv() {
            let reply = reply?;
            pending -= 1;
            apply_reply(reply, &display)?;
        }
        match decoded.recv_timeout(Duration::from_millis(100)) {
            Ok(OutputEvent::Received(item)) => {
                if display.is_some() {
                    write_character(
                        Decoded {
                            character: item.character,
                            wpm: item.wpm,
                        },
                        &display,
                        &wpm,
                    )?;
                } else {
                    wpm.store(item.wpm, Ordering::Relaxed);
                }
                buffer.push(item.character);
                last_character = Instant::now();
                while submit(
                    &jobs,
                    &mut buffer,
                    &mut start,
                    &mut previous,
                    false,
                    pending >= MAX_PENDING_JOBS,
                    &display,
                )? {
                    pending += 1;
                }
            }
            Ok(OutputEvent::Boundary(ack)) => {
                // Transmission must not wait for the model: replies are applied
                // later by source position, so the screen order stays correct.
                pending += usize::from(submit(
                    &jobs,
                    &mut buffer,
                    &mut start,
                    &mut previous,
                    true,
                    pending >= MAX_PENDING_JOBS,
                    &display,
                )?);
                previous.clear();
                ack.send(())
                    .map_err(|_| io::Error::other("thread trasmissione terminato"))?;
            }
            Ok(OutputEvent::Pause) => {
                pending += usize::from(submit(
                    &jobs,
                    &mut buffer,
                    &mut start,
                    &mut previous,
                    true,
                    pending >= MAX_PENDING_JOBS,
                    &display,
                )?);
                if let Some(display) = &display {
                    display
                        .lock()
                        .map_err(|_| io::Error::other("blocco output danneggiato"))?
                        .receive_pause()?;
                }
            }
            Ok(event) => transmit_event(event, &display)?,
            Err(RecvTimeoutError::Timeout) => {
                if last_character.elapsed() >= Duration::from_secs(2) {
                    pending += usize::from(submit(
                        &jobs,
                        &mut buffer,
                        &mut start,
                        &mut previous,
                        true,
                        pending >= MAX_PENDING_JOBS,
                        &display,
                    )?);
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                pending += usize::from(submit(
                    &jobs,
                    &mut buffer,
                    &mut start,
                    &mut previous,
                    true,
                    pending >= MAX_PENDING_JOBS,
                    &display,
                )?);
                break;
            }
        }
    }
    drop(jobs);
    while pending > 0 {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        match replies.recv_timeout(Duration::from_millis(100)) {
            Ok(reply) => {
                apply_reply(reply?, &display)?;
                pending -= 1;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("thread Ollama terminato"));
            }
        }
    }
    worker
        .join()
        .map_err(|_| io::Error::other("thread Ollama interrotto"))?;
    Ok(())
}

fn ollama_installed() -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).any(|dir| {
            std::fs::metadata(dir.join("ollama")).is_ok_and(|meta| meta.is_file())
        })
    })
}

/// Verifica il modello senza avviare nulla; l'errore spiega perche l'AI non e disponibile.
fn check_ollama(corrector: &mut Corrector) -> Result<(), String> {
    match corrector.verify_model() {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(error.to_string()),
        Err(error) if !ollama_installed() => Err(format!(
            "Ollama non risulta installato (comando 'ollama' assente dal PATH): {error}"
        )),
        Err(error) => Err(format!(
            "Ollama non e in esecuzione (avvialo con 'ollama serve'): {error}"
        )),
    }
}

fn run(config: Config) -> io::Result<()> {
    let rig = config.rigctld.map(rig::Rig::new);
    let radio_frequency = rig.as_ref().map(rig::Rig::frequency).transpose()?;
    let status = config.status;
    let model = config.ollama_model.clone();
    let port = config.ollama_port;
    let prompt = if config.ollama {
        let prompt = std::fs::read_to_string(&config.ollama_prompt).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "impossibile leggere il prompt {}: {error}",
                    config.ollama_prompt.display()
                ),
            )
        })?;
        if prompt.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "il prompt Ollama e vuoto",
            ));
        }
        Some(prompt)
    } else {
        None
    };
    let debug_log = config
        .ollama_debug
        .as_ref()
        .map(|path| {
            OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(path)
                .map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!(
                            "impossibile aprire il log Ollama {}: {error}",
                            path.display()
                        ),
                    )
                })
        })
        .transpose()?;
    let corrector = if let Some(prompt) = prompt {
        let mut corrector = Corrector::new(port, model, prompt, debug_log);
        match check_ollama(&mut corrector) {
            Ok(()) => Some(corrector),
            Err(message) => {
                eprintln!("cwvista: {message}; correzione AI disattivata, si prosegue senza");
                None
            }
        }
    } else {
        None
    };
    let ollama = corrector.is_some();
    let (decoded_tx, decoded_rx) = mpsc::sync_channel::<OutputEvent>(128);
    let (level_tx, level_rx) = mpsc::sync_channel::<(f64, bool)>(32);
    let wpm = Arc::new(AtomicU32::new(config.wpm.round() as u32));
    let output_wpm = Arc::clone(&wpm);
    let interactive = !config.stdin && io::stdin().is_terminal() && terminal::shared_terminal();
    let display = if (status || ollama || config.callsigns || interactive)
        && terminal::shared_terminal()
    {
        let mut display = terminal::Display::new(ollama, config.frequency);
        display.set_mycallsign(config.mycallsign.clone());
        if rig.is_some() {
            display.set_radio_frequency(radio_frequency);
        }
        if config.callsigns {
            display.enable_callsigns();
        }
        Some(Arc::new(Mutex::new(display)))
    } else {
        if config.callsigns {
            eprintln!("cwvista: --callsigns richiede stdout e stderr sullo stesso terminale; riconoscimento disattivato");
        }
        None
    };
    let output_display = display.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let output_stop = Arc::clone(&stop);
    let frequency = Arc::new(AtomicU64::new(config.frequency.to_bits()));
    let noise_filter = Arc::new(AtomicBool::new(false));
    let keyboard_done = Arc::new(AtomicBool::new(false));
    let rig_thread = rig.map(|rig| {
        let done = Arc::clone(&keyboard_done);
        let display = display.clone();
        thread::spawn(move || {
            let mut last = radio_frequency;
            let mut last_strength = terminal::RadioStrength::Unavailable;
            let mut strength_failed = false;
            if display.is_none() {
                if let Some(value) = last {
                    eprintln!("Frequenza radio: {}", terminal::format_radio_frequency(value));
                }
            }
            while !done.load(Ordering::Relaxed) {
                for _ in 0..10 {
                    if done.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                let value = match rig.frequency() {
                    Ok(value) => Some(value),
                    Err(error) => {
                        if last.is_some() {
                            eprintln!("cwvista: lettura frequenza radio fallita: {error}");
                        }
                        None
                    }
                };
                let strength = if display.is_some() {
                    match rig.strength() {
                        Ok(value) => {
                            strength_failed = false;
                            terminal::RadioStrength::Measured(value)
                        }
                        Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                            strength_failed = false;
                            terminal::RadioStrength::Unsupported
                        }
                        Err(error) => {
                            if !strength_failed {
                                eprintln!("cwvista: lettura S-meter radio fallita: {error}");
                            }
                            strength_failed = true;
                            terminal::RadioStrength::Unavailable
                        }
                    }
                } else {
                    last_strength
                };
                if value != last || strength != last_strength {
                    if let Some(display) = &display {
                        match display.lock() {
                            Ok(mut display) => {
                                display.set_radio_frequency(value);
                                display.set_radio_strength(strength);
                                if let Err(error) = display.redraw() {
                                    eprintln!("cwvista: errore visualizzazione radio: {error}");
                                }
                            }
                            Err(_) => eprintln!("cwvista: blocco output radio danneggiato"),
                        }
                    } else if let Some(value) = value {
                        eprintln!("Frequenza radio: {}", terminal::format_radio_frequency(value));
                    }
                    last = value;
                    last_strength = strength;
                }
            }
        })
    });
    let (transmit_tx, transmit_rx) = mpsc::sync_channel::<String>(1);
    let transmit_busy = Arc::new(AtomicBool::new(false));
    let transmit_abort = Arc::new(AtomicBool::new(false));
    let mut signal_guard = None;
    let keyboard = if interactive {
        let guard = tuning::SignalGuard::register(Arc::clone(&stop))?;
        let keyboard = tuning::Keyboard::open()?;
        if keyboard.is_some() {
            signal_guard = Some(guard);
        }
        keyboard
    } else {
        None
    };
    if keyboard.is_some() {
        if let Some(display) = &display {
            display
                .lock()
                .map_err(|_| io::Error::other("blocco output danneggiato"))?
                .enable_input();
        }
    }
    let callsign_thread = if config.callsigns {
        display.as_ref().map(|display| {
            let display = Arc::clone(display);
            callsign::start(Arc::clone(&keyboard_done), move |result| {
                match display.lock() {
                    Ok(mut display) => {
                        if let Err(error) = display.callsign_database(result) {
                            eprintln!("cwvista: errore visualizzazione CTY: {error}");
                        }
                    }
                    Err(_) => eprintln!("cwvista: blocco output CTY danneggiato"),
                }
            })
        })
    } else {
        None
    };
    let keyboard_thread = keyboard.map(|mut keyboard| {
        let frequency = Arc::clone(&frequency);
        let noise_filter = Arc::clone(&noise_filter);
        let done = Arc::clone(&keyboard_done);
        let stop = Arc::clone(&stop);
        let display = display.clone();
        let busy = Arc::clone(&transmit_busy);
        let abort = Arc::clone(&transmit_abort);
        let transmit_tx = transmit_tx.clone();
        let max_frequency = config.rate as f64 / 4.0;
        let macros = config.macro_texts.clone();
        thread::spawn(move || -> io::Result<()> {
            let result = (|| {
                let mut input = String::new();
                let mut cursor = 0usize;
                let mut history = tuning::TransmissionHistory::default();
                if let Some(display) = &display {
                    display
                        .lock()
                        .map_err(|_| io::Error::other("blocco output danneggiato"))?
                        .input(&input, cursor, None)?;
                }
                while !done.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                    for key in keyboard.read_keys()? {
                        match key {
                            tuning::Key::Tune(delta) => {
                                let current = f64::from_bits(frequency.load(Ordering::Relaxed));
                                let next = tuning::adjust_frequency(current, delta, max_frequency);
                                if next != current {
                                    frequency.store(next.to_bits(), Ordering::Relaxed);
                                    if let Some(display) = &display {
                                        display
                                            .lock()
                                            .map_err(|_| {
                                                io::Error::other("blocco output danneggiato")
                                            })?
                                            .frequency(next)?;
                                    } else {
                                        writeln!(io::stderr().lock(), "\nFrequenza: {next} Hz")?;
                                    }
                                }
                            }
                            tuning::Key::ToggleNoise => {
                                let enabled = !noise_filter.load(Ordering::Relaxed);
                                noise_filter.store(enabled, Ordering::Relaxed);
                                if let Some(display) = &display {
                                    display
                                        .lock()
                                        .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                        .noise_filter(enabled)?;
                                } else {
                                    writeln!(
                                        io::stderr().lock(),
                                        "\nFiltro anti-fruscio: {}",
                                        if enabled { "ON" } else { "OFF" }
                                    )?;
                                }
                            }
                            tuning::Key::PreviousTransmission | tuning::Key::NextTransmission => {
                                let previous_input = input.clone();
                                match key {
                                    tuning::Key::PreviousTransmission => history.previous(&mut input),
                                    tuning::Key::NextTransmission => history.next(&mut input),
                                    _ => unreachable!(),
                                }
                                if input != previous_input {
                                    cursor = input.len();
                                }
                                if let Some(display) = &display {
                                    display
                                        .lock()
                                        .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                        .input(&input, cursor, None)?;
                                }
                            }
                            tuning::Key::CursorLeft | tuning::Key::CursorRight => {
                                cursor = match key {
                                    tuning::Key::CursorLeft => cursor.saturating_sub(1),
                                    tuning::Key::CursorRight => (cursor + 1).min(input.len()),
                                    _ => unreachable!(),
                                };
                                if let Some(display) = &display {
                                    display
                                        .lock()
                                        .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                        .input(&input, cursor, None)?;
                                }
                            }
                            tuning::Key::Character(character) => {
                                let error = if input.len() < 512 {
                                    input.insert(cursor, character);
                                    cursor += 1;
                                    None
                                } else {
                                    Some("Massimo 512 caratteri".into())
                                };
                                if let Some(display) = &display {
                                    display
                                        .lock()
                                        .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                        .input(&input, cursor, error)?;
                                }
                            }
                            tuning::Key::Escape => {
                                // Stop a transmission in progress; otherwise Esc does nothing.
                                if busy.load(Ordering::SeqCst) {
                                    abort.store(true, Ordering::SeqCst);
                                }
                            }
                            tuning::Key::Macro(number) => {
                                let error = match &macros[usize::from(number) - 1] {
                                    None => Some(format!("Macro F{number} non definita")),
                                    Some(text) if input.len() + text.len() > 512 => {
                                        Some("Massimo 512 caratteri".into())
                                    }
                                    Some(text) => {
                                        input.insert_str(cursor, text);
                                        cursor += text.len();
                                        None
                                    }
                                };
                                if let Some(display) = &display {
                                    display
                                        .lock()
                                        .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                        .input(&input, cursor, error)?;
                                }
                            }
                            tuning::Key::InvalidInput => {
                                if let Some(display) = &display {
                                    display
                                        .lock()
                                        .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                        .input(
                                            &input,
                                            cursor,
                                            Some("Usare solo caratteri Morse ASCII".into()),
                                        )?;
                                }
                            }
                            tuning::Key::Backspace => {
                                if cursor > 0 {
                                    cursor -= 1;
                                    input.remove(cursor);
                                }
                                if let Some(display) = &display {
                                    display
                                        .lock()
                                        .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                        .input(&input, cursor, None)?;
                                }
                            }
                            tuning::Key::Enter => {
                                let submission = tuning::parse_submission(&input);
                                if let tuning::Submission::Command(command) = submission {
                                    input.clear();
                                    cursor = 0;
                                    if let Some(display) = &display {
                                        let mut display = display
                                            .lock()
                                            .map_err(|_| io::Error::other("blocco output danneggiato"))?;
                                        display.screen_command(command);
                                        display.input(&input, cursor, None)?;
                                    }
                                    continue;
                                }
                                let text = match submission {
                                    tuning::Submission::Transmit(text) => text,
                                    tuning::Submission::UnknownCommand => {
                                        if let Some(display) = &display {
                                            display
                                                .lock()
                                                .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                                .input(&input, cursor, Some("Comando sconosciuto: /HELP".into()))?;
                                        }
                                        continue;
                                    }
                                    tuning::Submission::Command(_) => unreachable!(),
                                };
                                let error = match transmit::normalize(text) {
                                    Err(error) => Some(error),
                                    Ok(text) => {
                                        if busy
                                            .compare_exchange(
                                                false,
                                                true,
                                                Ordering::SeqCst,
                                                Ordering::SeqCst,
                                            )
                                            .is_err()
                                        {
                                            Some("Trasmissione gia in corso".into())
                                        } else {
                                            abort.store(false, Ordering::SeqCst);
                                            if transmit_tx.send(text.clone()).is_err() {
                                                return Err(io::Error::other(
                                                    "thread decoder terminato",
                                                ));
                                            }
                                            if input.trim().starts_with("//") {
                                                history.record(input.trim().to_owned());
                                            } else {
                                                history.record(text);
                                            }
                                            input.clear();
                                            cursor = 0;
                                            None
                                        }
                                    }
                                };
                                if let Some(display) = &display {
                                    display
                                        .lock()
                                        .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                        .input(&input, cursor, error)?;
                                }
                            }
                        }
                    }
                }
                Ok(())
            })();
            let restore = keyboard.restore();
            if result.is_err() || restore.is_err() {
                stop.store(true, Ordering::Relaxed);
            }
            result.and(restore)
        })
    });

    let output = thread::spawn(move || -> io::Result<()> {
        let finish_display = output_display.clone();
        let result = if let Some(corrector) = corrector {
            correcting_output(
                decoded_rx,
                output_display,
                output_wpm,
                corrector,
                status,
                Arc::clone(&output_stop),
            )
        } else {
            for event in decoded_rx {
                let result = match event {
                    OutputEvent::Received(item) => {
                        write_character(item, &output_display, &output_wpm)
                    }
                    OutputEvent::Pause => {
                        if let Some(display) = &output_display {
                            display
                                .lock()
                                .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                .receive_pause()
                        } else {
                            Ok(())
                        }
                    }
                    OutputEvent::Boundary(ack) => ack
                        .send(())
                        .map_err(|_| io::Error::other("thread trasmissione terminato")),
                    event => transmit_event(event, &output_display),
                };
                if let Err(error) = result {
                    output_stop.store(true, Ordering::Relaxed);
                    return Err(error);
                }
            }
            Ok(())
        };
        if result.is_err() {
            output_stop.store(true, Ordering::Relaxed);
        }
        result?;
        if let Some(display) = finish_display {
            display
                .lock()
                .map_err(|_| io::Error::other("blocco output danneggiato"))?
                .finish_callsign()?;
        }
        Ok(())
    });
    let meter_wpm = Arc::clone(&wpm);
    let meter = thread::spawn(move || -> io::Result<()> {
        let mut last_update = Instant::now() - Duration::from_secs(1);
        let mut window_peak = 0.0_f64;
        let mut tone_in_window = false;
        let mut signal = SignalSampler::new(Instant::now());
        for (level, tone) in level_rx {
            window_peak = window_peak.max(level);
            tone_in_window |= tone;
            if display.is_some() {
                signal.record(Instant::now(), level);
            }
            let interval = if display.is_some() { 100 } else { 250 };
            if (status || display.is_some())
                && last_update.elapsed() >= Duration::from_millis(interval)
            {
                if let Some(display) = &display {
                    display
                        .lock()
                        .map_err(|_| io::Error::other("blocco output danneggiato"))?
                        .level(level, window_peak, tone_in_window, &signal.samples)?;
                    signal.samples.clear();
                } else {
                    let stderr = io::stderr();
                    let mut stderr = stderr.lock();
                    writeln!(
                        stderr,
                        "Livello: {level:.3}  WPM: {:3}",
                        meter_wpm.load(Ordering::Relaxed)
                    )?;
                    stderr.flush()?;
                }
                last_update = Instant::now();
                window_peak = 0.0;
                tone_in_window = false;
            }
        }
        Ok(())
    });
    let transmission = keyboard_thread.as_ref().map(|_| Transmission {
        requests: transmit_rx,
        busy: transmit_busy,
        abort: Arc::clone(&transmit_abort),
        wpm: Arc::clone(&wpm),
        stop: Arc::clone(&stop),
    });
    let processing = thread::spawn(move || {
        capture(
            config,
            decoded_tx,
            level_tx,
            stop,
            frequency,
            noise_filter,
            transmission,
        )
    });
    let processing_result = processing
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("thread decoder interrotto")));
    keyboard_done.store(true, Ordering::Relaxed);
    if let Some(thread) = rig_thread {
        thread.join().map_err(|_| io::Error::other("thread radio interrotto"))?;
    }
    if let Some(thread) = callsign_thread {
        thread
            .join()
            .map_err(|_| io::Error::other("thread CTY interrotto"))?;
    }
    let keyboard_result = match keyboard_thread {
        Some(thread) => thread
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("thread tastiera interrotto"))),
        None => Ok(()),
    };
    drop(signal_guard);
    let output_result = output
        .join()
        .map_err(|_| io::Error::other("thread output interrotto"))?;
    let meter_result = meter
        .join()
        .map_err(|_| io::Error::other("thread livello interrotto"))?;
    output_result?;
    keyboard_result?;
    processing_result?;
    meter_result
}

fn main() {
    let result = match parse_args() {
        Ok(Some(config)) => run(config).map_err(|e| e.to_string()),
        Ok(None) => {
            print!("{HELP}");
            Ok(())
        }
        Err(e) => Err(format!("{e}\nUse --help for options.")),
    };
    if let Err(error) = result {
        eprintln!("cwvista: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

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
        ).unwrap();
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
    fn signal_sampler_averages_intervals_instead_of_holding_peaks() {
        let start = Instant::now();
        let mut sampler = SignalSampler::new(start);
        sampler.record(start, 0.6);
        sampler.record(start + Duration::from_millis(50), 0.0);
        assert!(sampler.samples.is_empty());
        sampler.record(start + Duration::from_millis(100), 0.0);
        assert_eq!(sampler.samples.len(), 1);
        assert!((sampler.samples[0].1 - 0.2).abs() < 1e-12);
        sampler.record(start + Duration::from_millis(200), 0.0);
        assert_eq!(sampler.samples[1].1, 0.0);
    }

    struct ToneStream {
        block: usize,
        frequency: Arc<AtomicU64>,
        retune: bool,
    }

    fn config(wpm: f64) -> Config {
        Config {
            device: "default".into(),
            output_device: "default".into(),
            stdin: true,
            rate: 8000,
            frequency: 600.0,
            threshold: 0.01,
            wpm,
            status: false,
            callsigns: false,
            mycallsign: None,
            ollama: false,
            ollama_model: String::new(),
            ollama_port: 11434,
            ollama_prompt: PathBuf::new(),
            ollama_debug: None,
            rigctld: None,
            macros: Default::default(),
            macro_texts: Default::default(),
        }
    }

    #[test]
    fn macros_expand_mycallsign_and_validate_keys() {
        let map = |items: &[(&str, &str)]| -> std::collections::BTreeMap<String, String> {
            items.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
        };
        let texts = build_macros(
            &map(&[("f1", "cq cq de {MYCALL} {MYCALL} k"), ("F12", "73 de {mycall} sk")]),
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
        let config: Config = toml::from_str(
            "mycallsign = \"IZ1ABC\"\n[macros]\nf1 = \"CQ DE {MYCALL} K\"\n",
        )
        .unwrap();
        let texts = build_macros(&config.macros, config.mycallsign.as_deref()).unwrap();
        assert_eq!(texts[0].as_deref(), Some("CQ DE IZ1ABC K"));
    }

    #[test]
    fn sliding_windows_overlap_and_flush_short_blocks() {
        let mut buffer = String::new();
        let mut start = 0;
        let mut previous = String::new();
        let (jobs, receiver) = mpsc::channel();
        let text = "CQ CQ DE S9A TEST CQ CQ DE S59A TEST CQ CQ DE S59A TEST";
        for character in text.chars() {
            buffer.push(character);
            while submit(&jobs, &mut buffer, &mut start, &mut previous, false, false, &None).unwrap() {}
        }
        submit(&jobs, &mut buffer, &mut start, &mut previous, true, false, &None).unwrap();
        drop(jobs);
        let jobs: Vec<Job> = receiver.iter().collect();
        assert!(jobs.len() >= 2);
        for pair in jobs.windows(2) {
            let first = &pair[0];
            let second = &pair[1];
            assert!((25..=40).contains(&first.text.chars().count()));
            let overlap: String = first.text.chars().skip(first.commit_chars).collect();
            assert!(!overlap.is_empty());
            let second_uncommitted: String =
                second.text.chars().skip(second.context_chars).collect();
            assert!(second_uncommitted.starts_with(&overlap));
            assert_eq!(first.end, second.start);
        }
        assert_eq!(
            jobs.iter()
                .flat_map(|job| {
                    job.text
                        .chars()
                        .skip(job.context_chars)
                        .take(job.commit_chars)
                })
                .collect::<String>(),
            text
        );
        assert!(buffer.is_empty());
    }

    #[test]
    fn sliding_windows_bound_long_words_and_count_unicode_characters() {
        assert_eq!(window_bounds(&"A".repeat(39), false), None);
        assert_eq!(window_bounds(&"A".repeat(40), false), Some((40, 20)));
        assert_eq!(window_bounds("CQ", true), Some((2, 2)));
        assert_eq!(window_bounds(&"é".repeat(40), false), Some((40, 20)));
        assert_eq!(window_bounds("", true), None);
    }

    impl Read for ToneStream {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            if self.block == 330 {
                return Ok(0);
            }
            if self.retune && self.block == 160 {
                self.frequency.store(1200.0f64.to_bits(), Ordering::Relaxed);
            }
            let samples_per_block = bytes.len() / 2;
            for (index, pair) in bytes.chunks_exact_mut(2).enumerate() {
                let sample = if (160..210).contains(&self.block) {
                    let position = self.block * samples_per_block + index;
                    (12000.0 * (2.0 * PI * 1200.0 * position as f64 / 8000.0).sin()) as i16
                } else {
                    0
                };
                pair.copy_from_slice(&sample.to_le_bytes());
            }
            self.block += 1;
            Ok(bytes.len())
        }
    }

    #[test]
    fn silence_creates_one_pause_after_two_seconds_and_rearms() {
        let config = config(20.0);
        let mut audio = Vec::new();
        let mut segment = |tone: bool, milliseconds: usize| {
            let count = config.rate as usize * milliseconds / 1000;
            for _ in 0..count {
                let sample = if tone {
                    (12000.0 * (2.0 * PI * 600.0 * (audio.len() / 2) as f64
                        / f64::from(config.rate))
                    .sin()) as i16
                } else {
                    0
                };
                audio.extend_from_slice(&sample.to_le_bytes());
            }
        };
        segment(true, 64);
        segment(false, 1800);
        segment(true, 64);
        segment(false, 4000);
        segment(true, 64);
        segment(false, 2100);
        let frequency = AtomicU64::new(config.frequency.to_bits());
        let (decoded_tx, decoded_rx) = mpsc::sync_channel(128);
        let (levels_tx, _levels_rx) = mpsc::sync_channel(10);
        decode_audio(
            io::Cursor::new(audio),
            &config,
            &decoded_tx,
            &levels_tx,
            &AtomicBool::new(false),
            (&frequency, &AtomicBool::new(false)),
            None,
        )
        .unwrap();
        drop(decoded_tx);
        let events: String = decoded_rx
            .iter()
            .map(|event| match event {
                OutputEvent::Received(item) => item.character,
                OutputEvent::Pause => '|',
                _ => panic!("evento inatteso"),
            })
            .collect();
        assert_eq!(events, "E E| E|");
    }

    #[test]
    fn end_of_over_words_start_a_new_line() {
        let config = config(20.0);
        let mut audio = Vec::new();
        let mut segment = |tone: bool, milliseconds: usize| {
            let count = config.rate as usize * milliseconds / 1000;
            for _ in 0..count {
                let sample = if tone {
                    (12000.0 * (2.0 * PI * 600.0 * (audio.len() / 2) as f64
                        / f64::from(config.rate))
                    .sin()) as i16
                } else {
                    0
                };
                audio.extend_from_slice(&sample.to_le_bytes());
            }
        };
        // "E K E": K is -.-  (dot 60 ms, 20 WPM)
        segment(true, 60);
        segment(false, 420);
        for (tone, ms) in [(true, 180), (false, 60), (true, 60), (false, 60), (true, 180)] {
            segment(tone, ms);
        }
        segment(false, 420);
        segment(true, 60);
        segment(false, 300);
        let frequency = AtomicU64::new(config.frequency.to_bits());
        let (decoded_tx, decoded_rx) = mpsc::sync_channel(128);
        let (levels_tx, _levels_rx) = mpsc::sync_channel(10);
        decode_audio(
            io::Cursor::new(audio),
            &config,
            &decoded_tx,
            &levels_tx,
            &AtomicBool::new(false),
            (&frequency, &AtomicBool::new(false)),
            None,
        )
        .unwrap();
        drop(decoded_tx);
        let events: String = decoded_rx
            .iter()
            .map(|event| match event {
                OutputEvent::Received(item) => item.character,
                OutputEvent::Pause => '|',
                _ => panic!("evento inatteso"),
            })
            .collect();
        assert_eq!(events, "E K |E");
    }

    #[test]
    fn tuning_changes_the_frequency_used_for_audio_blocks() {
        for retune in [false, true] {
            let config = config(6.0);
            let frequency = Arc::new(AtomicU64::new(config.frequency.to_bits()));
            let source = ToneStream {
                block: 0,
                frequency: Arc::clone(&frequency),
                retune,
            };
            let (decoded_tx, decoded_rx) = mpsc::sync_channel(10);
            let (levels_tx, _levels_rx) = mpsc::sync_channel(10);
            decode_audio(
                source,
                &config,
                &decoded_tx,
                &levels_tx,
                &AtomicBool::new(false),
                (&frequency, &AtomicBool::new(false)),
                None,
            )
            .unwrap();
            drop(decoded_tx);
            let result: String = decoded_rx
                .iter()
                .map(|item| match item {
                    OutputEvent::Received(item) => item.character,
                    _ => panic!("evento inatteso"),
                })
                .collect();
            assert_eq!(result, if retune { "E" } else { "" });
        }
    }

    #[test]
    fn noise_filter_decodes_cw_with_noise_and_offset() {
        for (tone_frequency, noise_amplitude, wpm) in [
            (600.0, 8000, 20),
            (520.0, 3000, 20),
            (680.0, 3000, 20),
            (520.0, 0, 60),
            (600.0, 0, 60),
            (680.0, 0, 60),
        ] {
            let mut audio = Vec::new();
            let mut seed = 0x1234_5678u32;
            let mut segment = |tone: bool, units: usize| {
                for _ in 0..(9600 / wpm) * units {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let noise = (seed >> 16) as i32 * (noise_amplitude * 2) / 65_535 - noise_amplitude;
                    let signal = if tone {
                        10_000.0
                            * (2.0 * PI * tone_frequency * (audio.len() / 2) as f64 / 8000.0).sin()
                    } else {
                        0.0
                    };
                    audio.extend_from_slice(&((noise + signal as i32) as i16).to_le_bytes());
                }
            };
            segment(false, 10);
            for code in ["...", "---", "..."] {
                for (index, symbol) in code.chars().enumerate() {
                    if index > 0 {
                        segment(false, 1);
                    }
                    segment(true, if symbol == '.' { 1 } else { 3 });
                }
                segment(false, 3);
            }
            segment(false, 20);
            let config = config(wpm as f64);
            let frequency = AtomicU64::new(config.frequency.to_bits());
            let (decoded_tx, decoded_rx) = mpsc::sync_channel(128);
            let (levels_tx, _levels_rx) = mpsc::sync_channel(10);
            decode_audio(
                io::Cursor::new(audio),
                &config,
                &decoded_tx,
                &levels_tx,
                &AtomicBool::new(false),
                (&frequency, &AtomicBool::new(true)),
                None,
            )
            .unwrap();
            drop(decoded_tx);
            assert_eq!(
                decoded_rx
                    .iter()
                    .map(|item| match item {
                        OutputEvent::Received(item) => item.character,
                        _ => panic!("evento inatteso"),
                    })
                    .collect::<String>(),
                "SOS",
                "tone {tone_frequency} Hz, noise amplitude {noise_amplitude}, {wpm} WPM"
            );
        }
    }
}
