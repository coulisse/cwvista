//! Audio capture and the decoding loop that turns samples into output events.

use crate::config::Config;
use crate::decoder::{Decoder, Detector, ToneOffset};
use crate::output::{emit, OutputEvent};
use crate::shutdown::Shutdown;
use crate::{rig, terminal, transmit};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

pub struct SignalSampler {
    pub since: Instant,
    pub total: f64,
    pub count: usize,
    pub samples: Vec<(Instant, f64)>,
}

impl SignalSampler {
    pub fn new(now: Instant) -> Self {
        Self {
            since: now,
            total: 0.0,
            count: 0,
            samples: Vec::new(),
        }
    }

    pub fn record(&mut self, now: Instant, level: f64) {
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

pub struct Transmission {
    pub requests: Receiver<String>,
    pub busy: Arc<AtomicBool>,
    /// Set by the Esc key to interrupt the running transmission.
    pub abort: Shutdown,
    pub wpm: Arc<AtomicU32>,
    pub stop: Shutdown,
}

/// Words that normally close a transmission: K, KN, AR (+) and SK (>).
fn ends_over(word: &str) -> bool {
    matches!(word, "K" | "(" | "+" | ">")
}

pub fn decode_audio(
    mut input: impl Read,
    config: &Config,
    decoded: &SyncSender<OutputEvent>,
    levels: &SyncSender<(f64, bool, Option<ToneOffset>)>,
    stop: &Shutdown,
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
        if stop.is_requested() {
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
            if stop.is_requested() {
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
                    emit(decoded, OutputEvent::Received(item))?;
                }
                let events = decoded.clone();
                let global_stop = tx.stop.clone();
                let abort = tx.abort.clone();
                let wpm = Arc::clone(&tx.wpm);
                let freq = f64::from_bits(frequency.load(Ordering::Relaxed));
                let rate = config.rate;
                let device = config.output_device.clone();
                let rig = config.rigctld.map(rig::Rig::new);
                transmitter = Some(thread::spawn(move || {
                    let (ack_tx, ack_rx) = mpsc::channel();
                    emit(&events, OutputEvent::Boundary(ack_tx))?;
                    loop {
                        if global_stop.is_requested() || abort.is_requested() {
                            emit(&events, OutputEvent::TransmitEnd)?;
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
                    emit(&events, OutputEvent::TransmitStart(text.clone()))?;
                    let mut on_character = |c| emit(&events, OutputEvent::Transmitted(c));
                    // The transmitters watch one flag: raised by Esc or by shutdown.
                    let stop = Shutdown::default();
                    let finished = Arc::new(AtomicBool::new(false));
                    let watcher = {
                        let (stop, finished) = (stop.clone(), Arc::clone(&finished));
                        let (global_stop, abort) = (global_stop.clone(), abort.clone());
                        thread::spawn(move || {
                            while !finished.load(Ordering::Relaxed) {
                                if global_stop.is_requested() || abort.is_requested() {
                                    stop.request();
                                    break;
                                }
                                thread::sleep(Duration::from_millis(5));
                            }
                        })
                    };
                    let result = if let Some(rig) = rig {
                        rig.transmit(&text, stop.as_atomic(), &mut on_character)
                    } else {
                        transmit::transmit(
                            &text,
                            freq,
                            wpm.load(Ordering::Relaxed),
                            rate,
                            &device,
                            stop.as_atomic(),
                            on_character,
                        )
                    };
                    finished.store(true, Ordering::Relaxed);
                    let _ = watcher.join();
                    match result {
                        // Interrupted by Esc: end cleanly, the program keeps running.
                        Err(error)
                            if error.kind() == io::ErrorKind::Interrupted
                                && abort.is_requested()
                                && !global_stop.is_requested() => {}
                        other => other?,
                    }
                    emit(&events, OutputEvent::TransmitEnd)
                }));
                continue;
            }
        }
        bytes[count..].fill(0);
        for (sample, pair) in samples.iter_mut().zip(bytes.as_chunks::<2>().0) {
            *sample = i16::from_le_bytes(*pair);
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
        match levels.try_send((magnitude, tone, detector.offset())) {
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
            emit(decoded, OutputEvent::Received(item))?;
            if end_of_over {
                emit(decoded, OutputEvent::Pause)?;
                received_since_pause = false;
            }
        }
        if !tone
            && received_since_pause
            && samples_read.saturating_sub(last_tone_sample) >= u64::from(config.rate) * 2
        {
            emit(decoded, OutputEvent::Pause)?;
            received_since_pause = false;
        }
        if count < bytes.len() {
            break;
        }
    }
    if let Some(worker) = transmitter {
        if let Some(tx) = &transmission {
            tx.stop.request();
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
    if stop.is_requested() {
        return Ok(());
    }
    for item in decoder.finish(samples_read as f64 / config.rate as f64) {
        emit(decoded, OutputEvent::Received(item))?;
    }
    Ok(())
}

struct StoppableReader<'a, R> {
    input: R,
    pub stop: &'a Shutdown,
}

impl<R: Read + AsRawFd> Read for StoppableReader<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let mut descriptor = libc::pollfd {
            fd: self.input.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            if self.stop.is_requested() {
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

pub fn capture(
    config: Config,
    decoded: SyncSender<OutputEvent>,
    levels: SyncSender<(f64, bool, Option<ToneOffset>)>,
    stop: Shutdown,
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
        stop.request();
    }
    if (result.is_err() || stop.is_requested()) && child.try_wait()?.is_none() {
        if let Err(error) = child.kill() {
            if child.try_wait()?.is_none() {
                return Err(error);
            }
        }
    }
    let status = child.wait()?;
    result?;
    if !status.success() && !stop.is_requested() {
        return Err(io::Error::other(format!("arecord terminato con {status}")));
    }
    Ok(())
}
