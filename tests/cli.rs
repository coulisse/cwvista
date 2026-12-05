use std::f64::consts::PI;
use std::io::Read;
use std::io::Write;
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

fn debug_path() -> std::path::PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    std::env::temp_dir().join(format!(
        "cwvista-debug-test-{}-{}.log",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// The command line used to accept every setting as an option. These tests still
/// describe their setup that way; it is turned into a temporary TOML file here.
struct Legacy {
    command: Command,
    config: Option<std::path::PathBuf>,
}

impl std::ops::Deref for Legacy {
    type Target = Command;
    fn deref(&self) -> &Command {
        &self.command
    }
}

impl std::ops::DerefMut for Legacy {
    fn deref_mut(&mut self) -> &mut Command {
        &mut self.command
    }
}

impl Drop for Legacy {
    fn drop(&mut self) {
        if let Some(path) = &self.config {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn legacy(args: &[&str]) -> Legacy {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cwvista"));
    if args.is_empty() || args.iter().any(|arg| matches!(*arg, "--config" | "--help")) {
        command.args(args);
        return Legacy {
            command,
            config: None,
        };
    }
    let mut toml = String::new();
    let mut index = 0;
    while index < args.len() {
        match args[index] {
            "--stdin" => toml.push_str("stdin = true\n"),
            "--status" => {}
            "--callsigns" => toml.push_str("check-callsign = true\n"),
            "--ollama" => toml.push_str("ollama = true\n"),
            option => {
                index += 1;
                let value = args[index];
                let name = &option[2..];
                if ["rate", "frequency", "threshold", "wpm", "ollama-port"].contains(&name) {
                    toml.push_str(&format!("{name} = {value}\n"));
                } else {
                    toml.push_str(&format!("{name} = '{value}'\n"));
                }
            }
        }
        index += 1;
    }
    let path = debug_path().with_extension("toml");
    std::fs::write(&path, toml).unwrap();
    command.args(["--config", path.to_str().unwrap()]);
    Legacy {
        command,
        config: Some(path),
    }
}

fn audio(rate: u32, wpm: f64) -> Vec<u8> {
    let dot = (rate as f64 * 1.2 / wpm).round() as usize;
    let mut pcm = Vec::new();
    let mut index = 0usize;
    let mut segment = |on: bool, units: usize| {
        for _ in 0..dot * units {
            let value = if on {
                (12000.0 * (2.0 * PI * 600.0 * index as f64 / rate as f64).sin()) as i16
            } else {
                0
            };
            pcm.extend_from_slice(&value.to_le_bytes());
            index += 1;
        }
    };
    segment(false, 7);
    for (word_index, word) in ["...", "---", "...", "...", "---", "..."]
        .iter()
        .enumerate()
    {
        for (i, element) in word.chars().enumerate() {
            if i > 0 {
                segment(false, 1);
            }
            segment(true, if element == '.' { 1 } else { 3 });
        }
        segment(false, if word_index == 2 { 7 } else { 3 });
    }
    segment(false, 7);
    pcm
}

fn synthetic_cw(
    wpm: f64,
    noise: f64,
    interferer: f64,
    frequency: f64,
    jitter: f64,
    mut seed: u32,
) -> Vec<u8> {
    let codes = [
        ('C', "-.-."),
        ('Q', "--.-"),
        ('T', "-"),
        ('E', "."),
        ('S', "..."),
        ('D', "-.."),
        ('I', ".."),
        ('Z', "--.."),
        ('1', ".----"),
        ('A', ".-"),
        ('B', "-..."),
        ('5', "....."),
        ('9', "----."),
    ];
    let rate = 8000;
    let dot = (rate as f64 * 1.2 / wpm).round() as usize;
    let mut samples = Vec::new();
    let mut position = 0usize;
    let mut segment = |tone: bool, units: usize| {
        let length = if jitter > 0.0 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let variation = f64::from(seed >> 16) / 65535.0 * 2.0 - 1.0;
            (dot as f64 * units as f64 * (1.0 + jitter * variation)).round() as usize
        } else {
            dot * units
        };
        for _ in 0..length {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let random = f64::from(seed >> 16) / 65535.0 * 2.0 - 1.0;
            let signal = if tone {
                0.2 * (2.0 * PI * frequency * position as f64 / rate as f64).sin()
            } else {
                0.0
            };
            let qrm = interferer * (2.0 * PI * 700.0 * position as f64 / rate as f64).sin();
            let sample =
                ((signal + qrm + noise * random) * 32767.0).clamp(-32768.0, 32767.0) as i16;
            samples.extend_from_slice(&sample.to_le_bytes());
            position += 1;
        }
    };
    segment(false, 10);
    let words = ["CQ", "TEST", "DE", "IZ1ABC", "599"];
    for (word_index, word) in words.iter().enumerate() {
        for (char_index, character) in word.chars().enumerate() {
            let code = codes.iter().find(|(c, _)| *c == character).unwrap().1;
            for (symbol_index, symbol) in code.chars().enumerate() {
                if symbol_index > 0 {
                    segment(false, 1);
                }
                segment(true, if symbol == '.' { 1 } else { 3 });
            }
            if char_index + 1 < word.len() {
                segment(false, 3);
            }
        }
        segment(false, if word_index + 1 < words.len() { 7 } else { 10 });
    }
    samples
}

#[test]
fn decoder_handles_speed_mismatch_noise_and_adjacent_signal() {
    for (wpm, initial_wpm, noise, interferer, frequency, jitter, seed) in [
        (5.0, "20", 0.0, 0.0, 600.0, 0.0, 0x1234_5678),
        (10.0, "20", 0.0, 0.0, 600.0, 0.0, 0x1234_5678),
        (40.0, "20", 0.0, 0.0, 600.0, 0.0, 0x1234_5678),
        (20.0, "20", 0.14, 0.0, 600.0, 0.0, 0x1234_5678),
        (20.0, "20", 0.0, 0.15, 600.0, 0.0, 0x1234_5678),
        (60.0, "60", 0.0, 0.0, 600.0, 0.0, 0x1234_5678),
        (40.0, "20", 0.10, 0.0, 600.0, 0.12, 123),
        (20.0, "20", 0.0, 0.0, 660.0, 0.10, 123),
        (20.0, "20", 0.06, 0.0, 520.0, 0.05, 123),
        (20.0, "20", 0.06, 0.0, 680.0, 0.05, 123),
        (60.0, "60", 0.0, 0.0, 600.0, 0.12, 123),
    ] {
        let output = run_with_input(
            &["--stdin", "--frequency", "600", "--wpm", initial_wpm],
            &synthetic_cw(wpm, noise, interferer, frequency, jitter, seed),
        );
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            "CQ TEST DE IZ1ABC 599",
            "signal {wpm} WPM, initial {initial_wpm}, noise {noise}, interferer {interferer}, frequency {frequency}, jitter {jitter}; stderr: {}",
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

#[test]
fn decoder_tracks_speed_changes_between_words() {
    let mut input = Vec::new();
    for speed in [20.0, 40.0, 10.0, 30.0] {
        input.extend(synthetic_cw(speed, 0.0, 0.0, 600.0, 0.0, 123));
    }
    let output = run_with_input(&["--stdin", "--frequency", "600", "--wpm", "20"], &input);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "CQ TEST DE IZ1ABC 599 CQ TEST DE IZ1ABC 599 CQ TEST DE IZ1ABC 599 CQ TEST DE IZ1ABC 599"
    );
}

fn run_with_input(args: &[&str], input: &[u8]) -> std::process::Output {
    let mut command = legacy(args);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn decodes_streamed_pcm_at_multiple_sample_rates() {
    for rate in [8000, 48000] {
        let output = run_with_input(
            &["--stdin", "--rate", &rate.to_string()],
            &audio(rate, 20.0),
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8(output.stdout).unwrap(), "SOS SOS");
    }
}

#[test]
fn status_does_not_change_decoded_output() {
    let output = run_with_input(&["--stdin", "--status"], &audio(8000, 20.0));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "SOS SOS");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Level:"));
    assert!(!output.stderr.contains(&b'\r'));
}

#[test]
fn rigctld_connection_errors_are_reported() {
    let output = run_with_input(&["--stdin", "--rigctld", "not-an-address"], &[]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("rigctld"));
}

#[test]
fn rejects_truncated_pcm_and_invalid_options() {
    let output = run_with_input(&["--stdin"], &[0]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("sample truncated"));
    let output = legacy(&["--frequency", "NaN"]).output().unwrap();
    assert!(!output.status.success());
    let output = legacy(&["--output-device", ""]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("output-device"));
    let output = run_with_input(&["--stdin", "--output-device", "null"], &audio(8000, 20.0));
    assert!(output.status.success());
    assert_eq!(output.stdout, b"SOS SOS");
    for callsign in ["", "NOTACALL", "IZ1AAA/P", "IZ 1AAA"] {
        let output = run_with_input(&["--stdin", "--mycallsign", callsign], &[]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("mycallsign"));
    }
    let output = run_with_input(&["--stdin", "--mycallsign", "iz1aaa"], &audio(8000, 20.0));
    assert!(output.status.success());
    assert_eq!(output.stdout, b"SOS SOS");
}

#[test]
fn help_lists_every_supported_option() {
    let output = Command::new(env!("CARGO_BIN_EXE_cwvista"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for option in ["--config", "--help", "cwvista.toml", "/settings"] {
        assert!(help.contains(option), "missing {option}");
    }
    // Everything else moved into the configuration file.
    for removed in ["--device", "--rate", "--stdin", "--ollama"] {
        assert!(!help.contains(removed), "{removed} should be gone");
    }
}

struct TestConfig(std::path::PathBuf);

impl TestConfig {
    fn new(contents: &str) -> Self {
        let path = debug_path().with_extension("toml");
        std::fs::write(&path, contents).unwrap();
        Self(path)
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for TestConfig {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).unwrap();
    }
}

#[test]
fn toml_config_decodes_audio_and_uses_defaults() {
    let config = TestConfig::new(
        "stdin = true\nstatus = true\noutput-device = 'null'\nfrequency = 600\nwpm = 20\nmycallsign = 'iz1aaa'\n",
    );
    let output = run_with_input(&["--config", config.path()], &audio(8000, 20.0));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"SOS SOS");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Level:"));
}

#[test]
fn config_cannot_be_combined_with_any_argument() {
    let config = TestConfig::new("stdin = true\n");
    for args in [
        vec!["--config", config.path(), "--status"],
        vec!["--status", "--config", config.path()],
        vec!["--config", config.path(), "--config", config.path()],
        vec!["--help", "--config", config.path()],
        vec!["--config", "--help"],
        vec!["--config", config.path(), "extra"],
    ] {
        let output = run_with_input(&args, &[]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains("--config cannot be combined with any other argument"));
    }
    let output = run_with_input(&["--config"], &[]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--config requires a file path"));
}

#[test]
fn only_config_and_help_are_command_line_options() {
    for args in [
        ["--frequency", "600"],
        ["--stdin", "--status"],
        ["extra", ""],
    ] {
        let args: Vec<&str> = args.iter().copied().filter(|arg| !arg.is_empty()).collect();
        let output = Command::new(env!("CARGO_BIN_EXE_cwvista"))
            .args(&args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("unknown option"), "{error}");
        assert!(error.contains("only --config FILE and --help"), "{error}");
    }
}

#[test]
fn config_rejects_bad_files_and_invalid_values() {
    let missing_path = debug_path().with_extension("toml");
    let missing = run_with_input(&["--config", missing_path.to_str().unwrap()], &[]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("cannot read config file"));
    for (contents, expected) in [
        ("unknown-option = true\n", "unknown field"),
        ("stdin = 'true'\n", "invalid type"),
        ("rate = 7000\n", "rate must be"),
        ("frequency = 3000\n", "frequency must be"),
        ("mycallsign = 'NOTACALL'\n", "mycallsign"),
        (
            "ollama-debug = 'debug.log'\n",
            "ollama-debug requires ollama",
        ),
        ("rigctld = 'not-an-address'\n", "invalid"),
        ("stdin = true\nstdin = false\n", "duplicate key"),
    ] {
        let config = TestConfig::new(contents);
        let output = run_with_input(&["--config", config.path()], &[]);
        assert!(!output.status.success(), "{contents}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{contents}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn toml_config_passes_ollama_settings_to_the_worker() {
    let (port, server) = mock_ollama(
        "200 OK",
        r#"{"response":"CQ CQ","done":true,"done_reason":"stop"}"#,
    );
    let prompt = serde_json::to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/custom-prompt.md"
    ))
    .unwrap();
    let config = TestConfig::new(&format!(
        "stdin = true\nollama = true\nollama-model = 'qwen2.5:7b'\nollama-port = {port}\nollama-prompt = {prompt}\n"
    ));
    let output = run_with_input(&["--config", config.path()], &audio(8000, 20.0));
    let request: serde_json::Value = serde_json::from_str(&server.join().unwrap()).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"CQ CQ");
    assert_eq!(request["model"], "qwen2.5:7b");
    assert_eq!(request["system"], "Custom prompt for the test.\n");
}

#[test]
fn callsigns_without_a_shared_terminal_preserve_plain_stdout() {
    let output = run_with_input(&["--stdin", "--callsigns"], &audio(8000, 20.0));
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "SOS SOS");
    assert!(String::from_utf8_lossy(&output.stderr).contains("recognition disabled"));
}

fn read_request(stream: &mut std::net::TcpStream) -> (String, String) {
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let mut bytes = Vec::new();
    let mut chunk = [0; 1024];
    let (header_end, content_length) = loop {
        let count = stream.read(&mut chunk).unwrap();
        assert_ne!(count, 0);
        bytes.extend_from_slice(&chunk[..count]);
        if let Some(position) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..position]);
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            break (position + 4, length);
        }
    };
    while bytes.len() < header_end + content_length {
        let count = stream.read(&mut chunk).unwrap();
        assert_ne!(count, 0);
        bytes.extend_from_slice(&chunk[..count]);
    }
    let request_line = String::from_utf8_lossy(&bytes[..header_end])
        .lines()
        .next()
        .unwrap()
        .to_owned();
    let body = String::from_utf8(bytes[header_end..header_end + content_length].to_vec()).unwrap();
    (request_line, body)
}

fn respond_model_exists(stream: &mut std::net::TcpStream) {
    respond_model_with(stream, &["completion"]);
}

fn respond_model_with(stream: &mut std::net::TcpStream, capabilities: &[&str]) {
    let body = serde_json::json!({ "details": {}, "capabilities": capabilities }).to_string();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
    .unwrap();
}

fn mock_ollama(status: &str, body: &str) -> (u16, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (path, show_body) = read_request(&mut stream);
        assert!(path.starts_with("POST /api/show "));
        let show: serde_json::Value = serde_json::from_str(&show_body).unwrap();
        assert!(show["model"].is_string());
        // Only the models named here report the thinking capability.
        let name = show["model"].as_str().unwrap().to_lowercase();
        if name.contains("qwen3") || name.contains("spark") {
            respond_model_with(&mut stream, &["completion", "thinking"]);
        } else {
            respond_model_exists(&mut stream);
        }
        drop(stream);
        let (mut stream, _) = listener.accept().unwrap();
        let (path, body) = read_request(&mut stream);
        assert!(path.starts_with("POST /api/generate "));
        let generate: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(show["model"], generate["model"]);
        stream.write_all(response.as_bytes()).unwrap();
        body
    });
    (port, server)
}

#[test]
fn missing_model_disables_ai_and_continues() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (path, body) = read_request(&mut stream);
        assert!(path.starts_with("POST /api/show "));
        let response = r#"{"error":"model 'qwen3:8b' not found"}"#;
        write!(
            stream,
            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response.len(),
            response
        )
        .unwrap();
        body
    });
    let output = legacy(&[
        "--stdin",
        "--ollama",
        "--ollama-model",
        "qwen3:8b",
        "--ollama-port",
        &port.to_string(),
    ])
    .stdin(Stdio::null())
    .output()
    .unwrap();
    let request: serde_json::Value = serde_json::from_str(&server.join().unwrap()).unwrap();
    assert_eq!(request["model"], "qwen3:8b");
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("qwen3:8b"));
    assert!(error.contains("not installed"));
    assert!(error.contains("ollama pull qwen3:8b"));
    assert!(error.contains("AI correction disabled"));
}

#[test]
fn unavailable_ollama_is_distinguished_from_missing_model() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let output = legacy(&["--stdin", "--ollama", "--ollama-port", &port.to_string()])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("cannot verify the Ollama model"));
    assert!(error.contains("AI correction disabled"));
    assert!(!error.contains("not installed"));
}

#[test]
fn invalid_preflight_responses_are_not_reported_as_missing_models() {
    for (status, body, expected) in [
        (
            "500 Internal Server Error",
            r#"{"error":"server failure"}"#,
            "HTTP 500",
        ),
        (
            "404 Not Found",
            r#"{"error":"endpoint not found"}"#,
            "HTTP 404",
        ),
        ("200 OK", "not json", "invalid Ollama verification response"),
        ("200 OK", "{}", "without model details"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (path, _) = read_request(&mut stream);
            assert!(path.starts_with("POST /api/show "));
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let output = legacy(&["--stdin", "--ollama", "--ollama-port", &port.to_string()])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        server.join().unwrap();
        assert!(output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("not installed"));
    }
}

#[test]
fn ollama_corrects_decoded_audio_instead_of_printing_raw_text() {
    let (port, server) = mock_ollama(
        "200 OK",
        r#"{"response":"CQ CQ","done":true,"done_reason":"stop"}"#,
    );
    let output = run_with_input(
        &[
            "--stdin",
            "--status",
            "--ollama",
            "--ollama-port",
            &port.to_string(),
        ],
        &audio(8000, 20.0),
    );
    let body: serde_json::Value = serde_json::from_str(&server.join().unwrap()).unwrap();
    assert_eq!(body["prompt"], "SOS SOS");
    assert_eq!(body["model"], "qwen2.5:7b");
    assert_eq!(body["options"]["temperature"], 0);
    assert_eq!(body["options"]["top_p"], 0.1);
    assert_eq!(body["options"]["repeat_penalty"], 1.2);
    assert_eq!(body["options"]["num_ctx"], 2048);
    let system =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ollama-prompt.md")).unwrap();
    assert_eq!(body["system"], system);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"CQ CQ");
    let status = String::from_utf8_lossy(&output.stderr);
    assert!(status.contains("AI: processing"));
    assert!(!status.contains('\u{1f4a1}'));
    assert!(!status.contains("Ollama:"));
}

#[test]
fn overlapping_windows_revise_held_text_without_duplicate_output() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut requests = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while requests.len() < 3 && std::time::Instant::now() < deadline {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(error) => panic!("accept: {error}"),
            };
            let (path, body) = read_request(&mut stream);
            if path.starts_with("POST /api/show ") {
                respond_model_exists(&mut stream);
                continue;
            }
            assert!(path.starts_with("POST /api/generate "));
            let body: serde_json::Value = serde_json::from_str(&body).unwrap();
            let text = body["prompt"].as_str().unwrap();
            let corrected = match requests.len() {
                0 => text.replace("SOS", "S0S0"),
                1 => text.replace("SOS", "S0S"),
                _ => text.replace("SOS", "SOSS"),
            };
            let response = serde_json::json!({
                "response": corrected, "done": true, "done_reason": "stop"
            })
            .to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.len(),
                response
            )
            .unwrap();
            requests.push(body);
        }
        requests
    });
    let mut input = Vec::new();
    for _ in 0..8 {
        input.extend(audio(8000, 20.0));
    }
    let output = run_with_input(
        &["--stdin", "--ollama", "--ollama-port", &port.to_string()],
        &input,
    );
    let requests = server.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0]["prompt"], "SOS SOS SOS SOS SOS SOS SOS SOS");
    assert_eq!(requests[1]["prompt"], requests[0]["prompt"]);
    assert_eq!(
        requests[2]["prompt"],
        "SOS SOS SOS SOS SOS SOS SOS SOS SOS SOS"
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!(
            "{}{}{}",
            "S0S0 ".repeat(4),
            "S0S ".repeat(4),
            "SOSS ".repeat(7) + "SOSS"
        )
    );
}

#[test]
fn short_block_is_sent_after_inactivity_before_eof() {
    let (port, server) = mock_ollama(
        "200 OK",
        r#"{"response":"SOS SOS","done":true,"done_reason":"stop"}"#,
    );
    let mut command = legacy(&["--stdin", "--ollama", "--ollama-port", &port.to_string()]);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&audio(8000, 20.0))
        .unwrap();
    let (sender, received) = std::sync::mpsc::channel();
    thread::spawn(move || {
        sender.send(server.join()).unwrap();
    });
    let request = match received.recv_timeout(std::time::Duration::from_secs(8)) {
        Ok(request) => request.unwrap(),
        Err(error) => {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("no request during the pause: {error}");
        }
    };
    let body: serde_json::Value = serde_json::from_str(&request).unwrap();
    assert_eq!(body["prompt"], "SOS SOS");
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"SOS SOS");
}

#[test]
fn ollama_selected_qwen_models_use_zero_temperature() {
    for (model, disable_thinking) in [
        ("qwen2.5:3b", false),
        ("qwen2.5:7b", false),
        ("qwen3:8b", true),
        ("library/qwen3:8b", true),
        ("hf.co/XHToken/Spark-X2.5-1.7B-GGUF:Q4_K_M", true),
    ] {
        let (port, server) = mock_ollama(
            "200 OK",
            r#"{"response":"SOS SOS","done":true,"done_reason":"stop"}"#,
        );
        let output = run_with_input(
            &[
                "--stdin",
                "--ollama",
                "--ollama-model",
                model,
                "--ollama-port",
                &port.to_string(),
            ],
            &audio(8000, 20.0),
        );
        let body: serde_json::Value = serde_json::from_str(&server.join().unwrap()).unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"SOS SOS");
        assert_eq!(body["model"], model);
        assert_eq!(body["options"]["temperature"], 0);
        if disable_thinking {
            assert_eq!(body["think"], false);
        } else {
            assert!(body.get("think").is_none());
        }
    }
}

#[test]
fn ollama_reports_unchanged_response() {
    let (port, server) = mock_ollama(
        "200 OK",
        r#"{"response":"SOS SOS","done":true,"done_reason":"stop"}"#,
    );
    let output = run_with_input(
        &[
            "--stdin",
            "--status",
            "--ollama",
            "--ollama-port",
            &port.to_string(),
        ],
        &audio(8000, 20.0),
    );
    server.join().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"SOS SOS");
    assert!(String::from_utf8_lossy(&output.stderr).contains("AI: processing"));
}

#[test]
fn ollama_errors_are_reported() {
    let (port, server) = mock_ollama(
        "500 Internal Server Error",
        r#"{"error":"model unavailable"}"#,
    );
    let output = run_with_input(
        &[
            "--stdin",
            "--status",
            "--ollama",
            "--ollama-port",
            &port.to_string(),
        ],
        &audio(8000, 20.0),
    );
    server.join().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"SOS SOS");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Ollama"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("original text kept"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("AI: processing"));
}

#[test]
fn ollama_disconnect_after_preflight_preserves_received_text() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (path, _) = read_request(&mut stream);
        assert!(path.starts_with("POST /api/show "));
        drop(listener);
        respond_model_exists(&mut stream);
    });
    let output = run_with_input(
        &["--stdin", "--ollama", "--ollama-port", &port.to_string()],
        &audio(8000, 20.0),
    );
    server.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"SOS SOS");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("Ollama"));
    assert!(error.contains("original text kept"));
}

fn mock_ollama_recovering() -> (u16, thread::JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut requests = 0;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while requests < 3 && std::time::Instant::now() < deadline {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(error) => panic!("accept: {error}"),
            };
            let (path, body) = read_request(&mut stream);
            if path.starts_with("POST /api/show ") {
                respond_model_exists(&mut stream);
                continue;
            }
            assert!(path.starts_with("POST /api/generate "));
            requests += 1;
            if requests == 1 {
                continue;
            }
            let body: serde_json::Value = serde_json::from_str(&body).unwrap();
            let response = serde_json::json!({
                "response": body["prompt"].as_str().unwrap().replace("SOS", "S0S"),
                "done": true,
                "done_reason": "stop"
            })
            .to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.len(),
                response
            ).unwrap();
        }
        requests
    });
    (port, server)
}

#[test]
fn ollama_retries_after_runtime_failure() {
    let (port, server) = mock_ollama_recovering();
    let mut input = Vec::new();
    for _ in 0..8 {
        input.extend(audio(8000, 20.0));
    }
    let output = run_with_input(
        &["--stdin", "--ollama", "--ollama-port", &port.to_string()],
        &input,
    );
    assert_eq!(server.join().unwrap(), 3);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{}{}", "SOS ".repeat(4), "S0S ".repeat(11) + "S0S")
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("original text kept"));
}

#[test]
fn ollama_failure_and_recovery_update_terminal_indicator() {
    use std::fs::File;
    use std::os::fd::FromRawFd;

    let (port, server) = mock_ollama_recovering();
    let mut master = -1;
    let mut slave = -1;
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0
    );
    let mut master = unsafe { File::from_raw_fd(master) };
    let slave = unsafe { File::from_raw_fd(slave) };
    let mut command = legacy(&["--stdin", "--ollama", "--ollama-port", &port.to_string()]);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave))
        .spawn()
        .unwrap();
    // The command still owns the terminal's slave side: replace it so the reader sees EOF.
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let reader = thread::spawn(move || {
        let mut output = Vec::new();
        let result = master.read_to_end(&mut output);
        if let Err(error) = result {
            assert_eq!(error.raw_os_error(), Some(libc::EIO));
        }
        output
    });
    let mut input = Vec::new();
    for _ in 0..8 {
        input.extend(audio(8000, 20.0));
    }
    child.stdin.take().unwrap().write_all(&input).unwrap();
    let status = child.wait().unwrap();
    assert_eq!(server.join().unwrap(), 3);
    let output = String::from_utf8(reader.join().unwrap()).unwrap();
    assert!(status.success(), "{output}");
    let red = output.find(" AI \x1b[0m\x1b[1;91m●").unwrap();
    assert!(output[red..].contains(" AI \x1b[0m\x1b[90m●"));
    assert!(!output.contains("cwvista: Ollama:"));
}

#[test]
fn ollama_uses_the_selected_prompt_file() {
    let (port, server) = mock_ollama(
        "200 OK",
        r#"{"response":"SOS SOS","done":true,"done_reason":"stop"}"#,
    );
    let output = run_with_input(
        &[
            "--stdin",
            "--ollama",
            "--ollama-port",
            &port.to_string(),
            "--ollama-prompt",
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/custom-prompt.md"
            ),
        ],
        &audio(8000, 20.0),
    );
    let body: serde_json::Value = serde_json::from_str(&server.join().unwrap()).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(body["system"], "Custom prompt for the test.\n");
}

#[test]
fn missing_prompt_is_reported_before_capture() {
    let output = legacy(&[
        "--ollama",
        "--ollama-prompt",
        "/nonexistent-cwvista-prompt.md",
    ])
    .output()
    .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot read the prompt"));
}

#[test]
fn debug_log_contains_actual_request_and_response_and_appends() {
    use std::os::unix::fs::PermissionsExt;

    let path = debug_path();
    let (port, server) = mock_ollama(
        "200 OK",
        r#"{"response":"CQ CQ","done":true,"done_reason":"stop"}"#,
    );
    let output = run_with_input(
        &[
            "--stdin",
            "--ollama",
            "--ollama-port",
            &port.to_string(),
            "--ollama-prompt",
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/custom-prompt.md"
            ),
            "--ollama-debug",
            path.to_str().unwrap(),
        ],
        &audio(8000, 20.0),
    );
    server.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"CQ CQ");
    let log = std::fs::read_to_string(&path).unwrap();
    assert_eq!(log, "\n--- Input ---\nSOS SOS\n\n--- Output ---\nCQ CQ\n");
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
        0
    );

    let (port, server) = mock_ollama("500 Internal Server Error", r#"{"error":"unavailable"}"#);
    let output = run_with_input(
        &[
            "--stdin",
            "--ollama",
            "--ollama-port",
            &port.to_string(),
            "--ollama-debug",
            path.to_str().unwrap(),
        ],
        &audio(8000, 20.0),
    );
    server.join().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"SOS SOS");
    let appended = std::fs::read_to_string(&path).unwrap();
    assert!(appended.starts_with(&log));
    assert_eq!(appended, format!("{log}\n--- Input ---\nSOS SOS\n"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Ollama"));

    let (port, server) = mock_ollama(
        "200 OK",
        r#"{"response":"CQ CQ CQ","done":true,"done_reason":"length"}"#,
    );
    let output = run_with_input(
        &[
            "--stdin",
            "--ollama",
            "--ollama-port",
            &port.to_string(),
            "--ollama-debug",
            path.to_str().unwrap(),
        ],
        &audio(8000, 20.0),
    );
    server.join().unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("incomplete Ollama response"));
    assert_eq!(output.stdout, b"SOS SOS");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("{appended}\n--- Input ---\nSOS SOS\n\n--- Output ---\nCQ CQ CQ\n")
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn rejected_ollama_responses_preserve_text_and_later_windows_continue() {
    for (response, warning) in [
        (
            r#"{"response":"TRUNCATED","done":true,"done_reason":"length"}"#,
            "incomplete Ollama response",
        ),
        (
            r#"{"response":"REST哈达？ハーマY","done":true,"done_reason":"stop"}"#,
            "invalid Ollama correction",
        ),
        (
            r#"{"response":"","done":true,"done_reason":"stop"}"#,
            "invalid Ollama correction",
        ),
        (
            r#"{"done":true,"done_reason":"stop"}"#,
            "invalid Ollama correction",
        ),
        ("{invalid json", "invalid Ollama correction"),
    ] {
        assert_rejected_response_recovers(response, warning);
    }
}

fn assert_rejected_response_recovers(first_response: &'static str, warning: &str) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut count = 0;
        while count < 3 && std::time::Instant::now() < deadline {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(error) => panic!("accept: {error}"),
            };
            let (path, body) = read_request(&mut stream);
            if path.starts_with("POST /api/show ") {
                respond_model_exists(&mut stream);
                continue;
            }
            assert!(path.starts_with("POST /api/generate "));
            let request: serde_json::Value = serde_json::from_str(&body).unwrap();
            let response = if count == 0 {
                first_response.to_owned()
            } else {
                serde_json::json!({"response": request["prompt"], "done": true, "done_reason": "stop"})
                    .to_string()
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.len(),
                response
            )
            .unwrap();
            count += 1;
        }
        count
    });
    let mut input = Vec::new();
    for _ in 0..8 {
        input.extend(audio(8000, 20.0));
    }
    let output = run_with_input(
        &["--stdin", "--ollama", "--ollama-port", &port.to_string()],
        &input,
    );
    assert_eq!(server.join().unwrap(), 3);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        ["SOS SOS"; 8].join(" ")
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains(warning));
}

#[test]
fn debug_log_requires_ollama_and_a_writable_path() {
    let output = legacy(&["--ollama-debug", "unused.log"]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("ollama-debug requires ollama"));
    let output = legacy(&[
        "--ollama",
        "--ollama-debug",
        "/nonexistent-cwvista-dir/debug.log",
    ])
    .output()
    .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot open the Ollama log"));
}

/// Real recording from the line-in (CW QSO, tone about 684 Hz, noisy).
/// The transmitted text is unknown, so this only checks stable fragments of
/// the decoder output: it guards against regressions in the detector.
#[test]
fn real_line_in_recording_decodes_known_fragments() {
    let wav = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/cw_linein_20261204_d.wav"
    ))
    .unwrap();
    let output = run_with_input(&["--stdin", "--frequency", "684"], &wav[44..]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    for fragment in ["K6BW", "HA0LU", "RST 5NN 5NN"] {
        assert!(text.contains(fragment), "missing {fragment:?} in {text:?}");
    }
}
