mod audio;
mod callsign;
mod clipboard;
mod config;
mod correction;
mod decoder;
mod keyboard;
mod output;
mod rig;
mod settings;
mod shutdown;
mod terminal;
mod transmit;
mod tuning;

use audio::{capture, SignalSampler, Transmission};
use config::{parse_args, Config, HELP};
use correction::Corrector;
use decoder::ToneOffset;
use output::{
    check_ollama, correcting_output, lock_display, transmit_event, write_character, OutputEvent,
};
use shutdown::Shutdown;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// The corrector, and why it is switched off when Ollama cannot be used.
fn build_corrector(config: &Config) -> io::Result<(Option<Corrector>, Option<String>)> {
    let model = config.ollama_model.clone();
    let port = config.ollama_port;
    let prompt = if config.ollama {
        let prompt = std::fs::read_to_string(&config.ollama_prompt).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "cannot read the prompt {}: {error}",
                    config.ollama_prompt.display()
                ),
            )
        })?;
        if prompt.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the Ollama prompt is empty",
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
                        format!("cannot open the Ollama log {}: {error}", path.display()),
                    )
                })
        })
        .transpose()?;
    let Some(prompt) = prompt else {
        return Ok((None, None));
    };
    let mut corrector = Corrector::new(port, model, prompt, debug_log);
    match check_ollama(&mut corrector) {
        Ok(()) => Ok((Some(corrector), None)),
        Err(message) => Ok((
            None,
            Some(format!(
                "{message}; AI correction disabled, continuing without it"
            )),
        )),
    }
}

fn rig_monitor(
    rig: rig::Rig,
    radio_frequency: Option<u64>,
    display: Option<Arc<Mutex<terminal::Display>>>,
    done: Shutdown,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut last = radio_frequency;
        let mut last_strength = terminal::RadioStrength::Unavailable;
        let mut strength_failed = false;
        if display.is_none() {
            if let Some(value) = last {
                eprintln!(
                    "Radio frequency: {}",
                    terminal::format_radio_frequency(value)
                );
            }
        }
        while !done.is_requested() {
            for _ in 0..10 {
                if done.is_requested() {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
            let value = match rig.frequency() {
                Ok(value) => Some(value),
                Err(error) => {
                    if last.is_some() {
                        eprintln!("cwvista: failed to read radio frequency: {error}");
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
                            eprintln!("cwvista: failed to read radio S-meter: {error}");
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
                    match lock_display(display) {
                        Ok(mut display) => {
                            display.set_radio_frequency(value);
                            display.set_radio_strength(strength);
                            if let Err(error) = display.redraw() {
                                eprintln!("cwvista: radio display error: {error}");
                            }
                        }
                        Err(error) => eprintln!("cwvista: radio: {error}"),
                    }
                } else if let Some(value) = value {
                    eprintln!(
                        "Radio frequency: {}",
                        terminal::format_radio_frequency(value)
                    );
                }
                last = value;
                last_strength = strength;
            }
        }
    })
}

fn run_output(
    decoded_rx: Receiver<OutputEvent>,
    output_display: Option<Arc<Mutex<terminal::Display>>>,
    output_wpm: Arc<AtomicU32>,
    corrector: Option<Corrector>,
    output_stop: Shutdown,
) -> io::Result<()> {
    let finish_display = output_display.clone();
    let result = if let Some(corrector) = corrector {
        correcting_output(
            decoded_rx,
            output_display,
            output_wpm,
            corrector,
            output_stop.clone(),
        )
    } else {
        for event in decoded_rx {
            let result = match event {
                OutputEvent::Received(item) => write_character(item, &output_display, &output_wpm),
                OutputEvent::Pause => {
                    if let Some(display) = &output_display {
                        lock_display(display)?.receive_pause()
                    } else {
                        Ok(())
                    }
                }
                OutputEvent::Boundary(ack) => ack
                    .send(())
                    .map_err(|_| io::Error::other("transmit thread terminated")),
                event => transmit_event(event, &output_display),
            };
            if let Err(error) = result {
                output_stop.request();
                return Err(error);
            }
        }
        Ok(())
    };
    if result.is_err() {
        output_stop.request();
    }
    result?;
    if let Some(display) = finish_display {
        lock_display(&display)?.finish_callsign()?;
    }
    Ok(())
}

fn run_meter(
    level_rx: Receiver<(f64, bool, Option<ToneOffset>)>,
    display: Option<Arc<Mutex<terminal::Display>>>,
    meter_wpm: Arc<AtomicU32>,
) -> io::Result<()> {
    let mut last_update = Instant::now() - Duration::from_secs(1);
    let mut window_peak = 0.0_f64;
    let mut tone_in_window = false;
    let mut offset_in_window: Option<ToneOffset> = None;
    let mut signal = SignalSampler::new(Instant::now());
    for (level, tone, offset) in level_rx {
        window_peak = window_peak.max(level);
        tone_in_window |= tone;
        // A centered reading wins over an off-frequency one in the same window.
        if offset_in_window != Some(ToneOffset::Centered) && offset.is_some() {
            offset_in_window = offset;
        }
        if display.is_some() {
            signal.record(Instant::now(), level);
        }
        let interval = if display.is_some() { 100 } else { 250 };
        if last_update.elapsed() >= Duration::from_millis(interval) {
            if let Some(display) = &display {
                lock_display(display)?.level(
                    level,
                    window_peak,
                    (tone_in_window, offset_in_window),
                    &signal.samples,
                )?;
                signal.samples.clear();
            } else {
                let stderr = io::stderr();
                let mut stderr = stderr.lock();
                writeln!(
                    stderr,
                    "Level: {level:.3}  WPM: {:3}",
                    meter_wpm.load(Ordering::Relaxed)
                )?;
                stderr.flush()?;
            }
            last_update = Instant::now();
            window_peak = 0.0;
            tone_in_window = false;
            offset_in_window = None;
        }
    }
    Ok(())
}

fn run(config: Config) -> io::Result<()> {
    let config = if config.needs_setup {
        settings::first_run(config)?
    } else {
        config
    };
    let rig = config.rigctld.map(rig::Rig::new);
    let radio_frequency = rig.as_ref().map(rig::Rig::frequency).transpose()?;
    let (corrector, ai_warning) = build_corrector(&config)?;
    let ollama = corrector.is_some();
    let (decoded_tx, decoded_rx) = mpsc::sync_channel::<OutputEvent>(128);
    let (level_tx, level_rx) = mpsc::sync_channel::<(f64, bool, Option<ToneOffset>)>(32);
    let wpm = Arc::new(AtomicU32::new(config.wpm.round() as u32));
    let output_wpm = Arc::clone(&wpm);
    let interactive = !config.stdin && config::interactive_terminal();
    let display = if terminal::shared_terminal() {
        if interactive {
            // The animation is only decoration: ignore terminal errors.
            let _ = terminal::splash(&config.output_device, config.frequency);
        }
        let mut display = terminal::Display::new(ollama, config.frequency);
        display.set_mycallsign(config.mycallsign.clone());
        if rig.is_some() {
            display.set_radio_frequency(radio_frequency);
        }
        if config.check_callsign {
            display.enable_callsigns();
        }
        Some(Arc::new(Mutex::new(display)))
    } else {
        if config.check_callsign {
            eprintln!("cwvista: check-callsign requires stdout and stderr on the same terminal; recognition disabled");
        }
        None
    };
    let output_display = display.clone();
    let stop = Shutdown::default();
    let output_stop = stop.clone();
    let frequency = Arc::new(AtomicU64::new(config.frequency.to_bits()));
    let noise_filter = Arc::new(AtomicBool::new(false));
    let keyboard_done = Shutdown::default();
    let rig_thread =
        rig.map(|rig| rig_monitor(rig, radio_frequency, display.clone(), keyboard_done.clone()));
    let (transmit_tx, transmit_rx) = mpsc::sync_channel::<String>(1);
    let transmit_busy = Arc::new(AtomicBool::new(false));
    let transmit_abort = Shutdown::default();
    let mut signal_guard = None;
    let keyboard = if interactive {
        let guard = tuning::SignalGuard::register(stop.to_arc())?;
        let keyboard = tuning::Keyboard::open()?;
        if keyboard.is_some() {
            signal_guard = Some(guard);
        }
        keyboard
    } else {
        None
    };
    let mut keyboard = keyboard;
    if keyboard.is_some() {
        if let Some(display) = &display {
            lock_display(display)?.enable_input();
        }
    }
    // Clicks copy words from the screen, so they are only wanted when there is one.
    if display.is_some() {
        if let Some(keyboard) = &mut keyboard {
            keyboard.enable_mouse()?;
        }
    }
    // Without a screen, or without a keyboard thread to show it, print the warning.
    let startup_notice = match (&display, keyboard.is_some(), ai_warning) {
        (Some(_), true, warning) => warning,
        (_, _, Some(warning)) => {
            eprintln!("cwvista: {warning}");
            None
        }
        _ => None,
    };
    let callsign_thread = if config.check_callsign {
        display.as_ref().map(|display| {
            let display = Arc::clone(display);
            callsign::start(
                config.cty_url.clone(),
                keyboard_done.clone(),
                move |result| match lock_display(&display) {
                    Ok(mut display) => {
                        if let Err(error) = display.callsign_database(result) {
                            eprintln!("cwvista: CTY display error: {error}");
                        }
                    }
                    Err(error) => eprintln!("cwvista: CTY: {error}"),
                },
            )
        })
    } else {
        None
    };
    let farewell = Arc::new(AtomicBool::new(false));
    let mycallsign = config.mycallsign.clone();
    let keyboard_thread = keyboard.map(|keyboard| {
        let context = keyboard::Context {
            frequency: Arc::clone(&frequency),
            noise_filter: Arc::clone(&noise_filter),
            done: keyboard_done.clone(),
            stop: stop.clone(),
            display: display.clone(),
            busy: Arc::clone(&transmit_busy),
            abort: transmit_abort.clone(),
            transmit_tx: transmit_tx.clone(),
            max_frequency: config.rate as f64 / 4.0,
            macros: config.macro_texts.clone(),
            config: config.clone(),
            farewell: Arc::clone(&farewell),
            startup_notice: startup_notice.clone(),
        };
        thread::spawn(move || keyboard::run(keyboard, context))
    });

    let corrector = corrector.map(|mut corrector| {
        corrector.noise_filter = Arc::clone(&noise_filter);
        corrector
    });
    let output = thread::spawn(move || {
        run_output(
            decoded_rx,
            output_display,
            output_wpm,
            corrector,
            output_stop,
        )
    });
    let meter_wpm = Arc::clone(&wpm);
    let meter = thread::spawn(move || run_meter(level_rx, display, meter_wpm));
    let transmission = keyboard_thread.as_ref().map(|_| Transmission {
        requests: transmit_rx,
        busy: transmit_busy,
        abort: transmit_abort.clone(),
        wpm: Arc::clone(&wpm),
        stop: stop.clone(),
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
        .unwrap_or_else(|_| Err(io::Error::other("decoder thread interrupted")));
    keyboard_done.request();
    if let Some(thread) = rig_thread {
        thread
            .join()
            .map_err(|_| io::Error::other("radio thread interrupted"))?;
    }
    if let Some(thread) = callsign_thread {
        thread
            .join()
            .map_err(|_| io::Error::other("CTY thread interrupted"))?;
    }
    let keyboard_result = match keyboard_thread {
        Some(thread) => thread
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("keyboard thread interrupted"))),
        None => Ok(()),
    };
    drop(signal_guard);
    let output_result = output
        .join()
        .map_err(|_| io::Error::other("output thread interrupted"))?;
    let meter_result = meter
        .join()
        .map_err(|_| io::Error::other("level thread interrupted"))?;
    if farewell.load(Ordering::SeqCst) {
        // After /QUIT, leave a greeting below the screen.
        let greeting = mycallsign
            .as_deref()
            .map_or_else(|| "73".to_owned(), |call| format!("73 de {call}"));
        let _ = writeln!(io::stdout().lock(), "\r\n{greeting}");
    }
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
    use crate::audio::decode_audio;
    use crate::correction::Job;
    use crate::output::{submit, window_bounds};
    use std::f64::consts::PI;
    use std::io::Read;
    use std::path::PathBuf;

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
            _status: None,
            check_callsign: false,
            mycallsign: None,
            ollama: false,
            ollama_model: String::new(),
            ollama_port: 11434,
            ollama_prompt: PathBuf::new(),
            ollama_debug: None,
            rigctld: None,
            cty_url: callsign::DEFAULT_URL.into(),
            macros: Default::default(),
            macro_texts: Default::default(),
            path: None,
            needs_setup: false,
        }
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
            while submit(
                &jobs,
                &mut buffer,
                &mut start,
                &mut previous,
                false,
                false,
                &None,
            )
            .unwrap()
            {}
        }
        submit(
            &jobs,
            &mut buffer,
            &mut start,
            &mut previous,
            true,
            false,
            &None,
        )
        .unwrap();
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
            for (index, pair) in bytes.as_chunks_mut::<2>().0.iter_mut().enumerate() {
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
                    (12000.0
                        * (2.0 * PI * 600.0 * (audio.len() / 2) as f64 / f64::from(config.rate))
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
            &Shutdown::default(),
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
                _ => panic!("unexpected event"),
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
                    (12000.0
                        * (2.0 * PI * 600.0 * (audio.len() / 2) as f64 / f64::from(config.rate))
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
        for (tone, ms) in [
            (true, 180),
            (false, 60),
            (true, 60),
            (false, 60),
            (true, 180),
        ] {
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
            &Shutdown::default(),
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
                _ => panic!("unexpected event"),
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
                &Shutdown::default(),
                (&frequency, &AtomicBool::new(false)),
                None,
            )
            .unwrap();
            drop(decoded_tx);
            let result: String = decoded_rx
                .iter()
                .map(|item| match item {
                    OutputEvent::Received(item) => item.character,
                    _ => panic!("unexpected event"),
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
                    let noise =
                        (seed >> 16) as i32 * (noise_amplitude * 2) / 65_535 - noise_amplitude;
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
                &Shutdown::default(),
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
                        _ => panic!("unexpected event"),
                    })
                    .collect::<String>(),
                "SOS",
                "tone {tone_frequency} Hz, noise amplitude {noise_amplitude}, {wpm} WPM"
            );
        }
    }
}
