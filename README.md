![](media/logo.png)
![License](https://img.shields.io/badge/license-MIT-blue)
![rust](https://img.shields.io/badge/language-Rust-orange)

# cwvista

**cwvista** is a **Linux** terminal application written in **Rust** (2021
edition), derived from cWizard. It decodes Morse CW audio in real time and can
transmit Morse text as audio or through a radio controlled by Hamlib. It can
optionally recognize callsigns and use a local Ollama model to correct received
text.

## Requirements

- **Operating system:** Linux, with a terminal supporting Unicode and ANSI colors.
- **Build:** Rust toolchain and Cargo. Cargo downloads the Rust dependencies
  listed in `Cargo.toml`.
- **Audio:** `arecord` to capture audio and `aplay` to transmit audio tones;
  both are provided by the `alsa-utils` package. `arecord` is not needed with
  `--stdin`; `aplay` is not needed for Hamlib TX.
- **Callsigns, optional:** an Internet connection at least on the
  first use of `--callsigns`, to download the CTY database.
- **Ollama, optional:** a running local [Ollama](https://ollama.com/) server,
  an installed model, and an accessible prompt file. Audio is not sent to
  Ollama: the program sends decoded text.
- **Hamlib, optional:** [Hamlib](https://hamlib.github.io/) with `rigctld`
  running separately and connected to the radio; the radio and backend must
  support the required operations. `rigctl` is useful for listing models.

For example, on Debian/Ubuntu, install the audio tools with:

```console
sudo apt install alsa-utils
```

## Build and run

From the project directory:

```console
cargo build --release
```

Start receiving with a 600 Hz CW tone:

```console
./target/release/cwvista --frequency 600 --status
```

The default ALSA device must be configured to capture the desired microphone or
audio input. To list devices:

```console
arecord -L
```

Use `--device NAME` to select one. Text is written to stdout; when stdout and
stderr share a terminal, `--status` shows the level bar and estimated WPM above
the continuous text. The screen shows the most recent text and starts a new
line after two seconds of audio silence. This line break is visual only and is
not added to redirected output. To keep the complete text, redirect stdout to
a file; status is then written separately to stderr. Ctrl-C stops capture.
`--help` lists all options.

## Options

| Option | Usage | Default |
| --- | --- | --- |
| `-h`, `--help` | Show help and exit | |
| `--config PATH` | Read options from a TOML file instead of other command-line arguments | unset |
| `--device NAME` | ALSA device used by `arecord` | `default` |
| `--output-device NAME` | ALSA device used by `aplay` for audio transmission | `default` |
| `--stdin` | Read raw PCM from stdin instead of using `arecord` | off |
| `--rate HZ` | Sample rate, from 8000 to 192000 Hz | `8000` |
| `--frequency HZ` | Tone frequency, from 100 Hz to one quarter of `--rate` | `600` |
| `--threshold N` | Minimum normalized threshold, from 0.0001 to 1 | `0.01` |
| `--wpm N` | Initial speed estimate, from 5 to 60 WPM | `20` |
| `--rigctld IP:PORT` | Enable a Hamlib radio through rigctld; numeric IP and port | off |
| `--status` | Show frequency, filter, level and WPM | off |
| `--callsigns` | Highlight plausible callsigns and show DXCC data | off |
| `--mycallsign CALL` | Show your callsign and exclude it from the CTY list; does not enable `--callsigns` | unset |
| `--ollama` | Enable local correction | off |
| `--ollama-model NAME` | Installed Ollama model | `qwen2.5:0.5b` |
| `--ollama-port N` | Local Ollama port, from 1 to 65535 | `11434` |
| `--ollama-prompt FILE` | System prompt file | `./ollama-prompt.md` |
| `--ollama-debug FILE` | Append requests and responses to a log; requires `--ollama` | off |

`--ollama-model`, `--ollama-port` and `--ollama-prompt` configure Ollama but do
not enable it: `--ollama` is also required. A callsign set with `--mycallsign`
must be supplied on every launch, either on the command line or in the config
file.

## Configuration file

Use `--config PATH` on its own: it cannot be combined with any other argument,
including `--help` or another `--config`. In TOML, keys are the long option
names without `--`; flags use `true` or `false`. Omitted keys use the same
defaults as the command line. Unknown or duplicate keys, invalid types, and
values outside the usual option ranges are rejected. The same dependencies
apply, including `ollama-debug` requiring `ollama = true`.

The following example creates a file containing every supported setting;
optional settings without a default are commented out:

```console
cat > cwvista.toml <<'EOF'
device = "default"
output-device = "default"
stdin = false
rate = 8000
frequency = 600
threshold = 0.01
wpm = 20
status = true
callsigns = false
# mycallsign = "IZ1ABC"
# rigctld = "127.0.0.1:4532"
ollama = false
ollama-model = "qwen2.5:0.5b"
ollama-port = 11434
ollama-prompt = "./ollama-prompt.md"
# ollama-debug = "ollama-debug.log"
EOF
```

Start with this file:

```console
./target/release/cwvista --config cwvista.toml
```

Paths in the file are resolved relative to the current working directory, not
the config file's directory. Prefix a config filename beginning with `-` with
`./`.

## Usage examples

Run all commands below from the project directory, replacing example devices,
callsigns and addresses with your own. Each block is independent unless stated
otherwise.

Show help:

```console
./target/release/cwvista --help
```

Receive and show status:

```console
./target/release/cwvista --status
```

Recognize received callsigns, excluding your own from the list:

```console
./target/release/cwvista --status --callsigns --mycallsign IZ1ABC
```

Select the input, tone, threshold and initial speed:

```console
./target/release/cwvista --device hw:1,0 --frequency 700 --threshold 0.02 --wpm 25 --status
```

Select separate audio input and output devices:

```console
./target/release/cwvista --device hw:1,0 --output-device hw:2,0 --status
```

Use a different sample rate:

```console
./target/release/cwvista --rate 48000 --frequency 700 --status
```

Read raw PCM from stdin and save the decoded text:

```console
arecord -q -t raw -f S16_LE -c 1 -r 8000 | ./target/release/cwvista --stdin --rate 8000 --status > received.txt
```

Use a running Ollama server with an installed model and a diagnostic log:

```console
./target/release/cwvista --status --ollama --ollama-model qwen3:8b --ollama-port 11434 --ollama-prompt ./ollama-prompt.md --ollama-debug ollama-debug.log
```

Hamlib usage and Ollama setup are described in their respective sections below.

## Callsign recognition

`--callsigns` requires an Internet connection at least on first use. HTTPS
downloads are handled internally; no external downloader is required.
A separate thread downloads the public
[CTY database from country-files.com](https://www.country-files.com/cty/cty_wt_mod.dat)
and saves it to `${XDG_CACHE_HOME:-$HOME/.cache}/cwcli/cty_wt_mod.dat`. The
`cwcli` cache name is retained for compatibility with the previous version.
The cache is checked daily and refreshed when it is at least seven days old;
if the download fails, the previous valid cache is retained and the screen
reports the error (`CTY!` when using the cache). Downloading does not block
decoding. Until a callsign is recognized, the callsign area shows the cache
file's full path and last modification date in local time; it reports when
the file has not yet been downloaded.

When stdout and stderr share a terminal, three rows below the status show the
three most recent distinct callsigns, newest at the bottom, with their DXCC
entity, continent, CQ and ITU zones, approximate coordinates and UTC offset.
A row separates the callsigns from RX/TX text. On very small terminals the
callsign area is reduced and the separator is omitted if necessary to retain
a text row. Coordinates use positive longitude east. These are prefix data,
not necessarily the station's actual location; UTC does not automatically
account for daylight saving time. Portable prefixes and exact CTY exceptions
are recognized; `/MM` and `/AM` are not assigned to a country. A new
occurrence of a previously seen callsign moves it to the bottom row.
In CTY rows callsigns are highlighted in green, details remain light, and CTY
errors are highlighted in red. The list contains received callsigns only, not
transmitted ones.

Use `--mycallsign` to specify your base callsign. It is excluded from CTY
recognition, including with portable prefixes or suffixes separated by `/`,
but remains in received or transmitted text and appears in the status bar.
This option does not enable `--callsigns`.

A complete, plausible callsign with a known prefix appears in green; the last
word is considered complete after two seconds of inactivity or at end of input.
With Ollama, it remains yellow while pending and turns green if recognized,
even after correction. The check verifies the format and prefix; **it does not
prove that a callsign is assigned or active**, and false positives are
possible. Without a shared terminal, recognition is disabled with a warning
on stderr and stdout remains plain text.

## Interface and decoding

The status bar represents the selected tone level on a logarithmic scale from
-60 to 0 dB relative to normalized amplitude. The magenta `┃` marker holds
the peak for two seconds, on the same uniform gray background as the bar.
The bar is available on a shared terminal and falls gradually at 30 dB per
second while responding immediately to increases. The decay affects only the
display, not decoding; redirected status remains textual. On wider terminals
the status line highlights frequency, filter and WPM, and colors the bar from
green through yellow to red; narrow terminals use a compact layout.

When there is room, the compact `AUDIO` graph below the status shows adjacent
rectangles for the average tone level over time, sampled approximately every
100 ms with up to 6.4 seconds of history. Current level and peak appear before
the history. The scale is logarithmic like the bar; gaps between samples are
interpolated and therefore do not show the actual behavior during
interruptions. The graph is hidden on small terminals. The dot next to `AUDIO`
is green when the decoder detected a CW tone during the last update, red while
transmitting, and gray otherwise. When Ollama is enabled, the dot next to `AI`
is green during a request, red on error or invalid response, and gray when idle.

The initial tone frequency is 600 Hz and the sample rate is 8000 Hz. Tune
`--frequency` to the tone and, if necessary, adjust `--threshold` (minimum
normalized amplitude) to exclude noise. The Goertzel detector uses a 14 ms
window updated every 4 ms (32 samples at 8000 Hz), with separate activation and
release thresholds also adapted to broadband noise. Increased selectivity
attenuates tones far from the configured frequency: tune close to the received
signal. Speed is estimated from recent signal timings; pulses that are too
short are discarded. 8000 Hz is recommended for CW reception.

During interactive capture with `arecord`, use Page Up and Page Down to
increase or decrease the tone frequency by 10 Hz. With `--status`, the current
frequency appears in the status line. The keys require stdin, stdout and
stderr on the same foreground terminal; they are inactive with `--stdin` or
redirected output.

Press `Ctrl+N` to toggle the noise-reduction filter; `NR: ON/OFF` in the
status line shows the selection. It is off at startup. The filter reduces
false detections from noise by comparing energy near the selected tone with
total energy over a 28 ms window before deciding whether to decode a tone.
It checks nearby frequencies as well, to tolerate small tuning offsets. The
bar measures the level before this check, so it does not change when NR is
enabled. The filter does not modify the audio, may still decode noise or reject
weak CW signals, and does not remove interference on the same frequency.

## Morse transmission

Enter starts transmission, and
Backspace deletes the previous character; the limit is 512 characters. ASCII
characters present in the program's Morse alphabet are accepted, as well as
`=`, `+` and `-`. Unsupported characters are reported before transmission.
Lowercase is converted to uppercase. You can prepare another message while
transmitting, but must wait for the end before pressing Enter.

Up and down arrows recall messages sent in the current session; moving past the
most recent restores the draft. Left and right arrows move the cursor in the
TX text.

The TX input also accepts these case-insensitive screen commands. Press Enter
to run them; they are not transmitted:

- `/CLEAR` clears the displayed RX/TX text, but keeps settings and callsigns.
- `/CLEAR CALLS` clears the recent callsigns until new ones are received.
- `/CLEAR AUDIO` clears the audio graph history, without resetting the meter.
- `/REDRAW` redraws the screen without clearing its contents.
- `/HELP` shows this command list; start typing to close it.

Unknown commands are reported without transmitting. To transmit text beginning
with `/`, enter two leading slashes, for example `//P`; it is sent as `/P`.
Screen commands do not interrupt an ongoing transmission.

Without Hamlib, `aplay` plays the tone at the current frequency on the ALSA
playback device selected by `--output-device` (`default` by default). Speed
follows the most recently received WPM; before
receiving, `--wpm` is used. Transmitted text appears progressively in magenta
in the continuous text. Reception is suspended during transmission and
resumes afterward: signals received in the meantime are lost. With Ollama,
pending received text is completed before transmission; transmitted text is
not sent to the model. This feature generates audio only: it does not control
a radio's PTT. It is unavailable with `--stdin` or redirected output.

### Radio with Hamlib

Install Hamlib, including `rigctld` and optionally `rigctl`. On Debian/Ubuntu,
the tools are available in the `libhamlib-utils` package:

```console
sudo apt install libhamlib-utils
```

To list available models:

```console
rigctl -l
```

To use the radio's CW generator and read frequency and S-meter, start `rigctld`
separately, selecting the model, port and serial speed. For example, for an
IC-7300 (Hamlib model 3073), in one terminal:

```console
rigctld -m 3073 -r /dev/ttyUSB0 -s 19200 -T 127.0.0.1
```

Leave the server running and, in another terminal, run from the project
directory:

```console
./target/release/cwvista --rigctld 127.0.0.1:4532 --status
```

The device and speed are examples: use those configured on your radio.
`rigctl -l` lists Hamlib models. The rigctld server does not authenticate
clients: do not expose it on untrusted networks.

The bar shows `RF` (VFO frequency reported by the radio) and `Tone` (decoder
audio tone). After the frequency, `S.` shows the S-meter based on Hamlib
`STRENGTH`, updated approximately once per second: below S9 it shows an
approximate S value in 6 dB steps; above S9 it shows additional dB (`+100`
means 100 dB above S9; `>+999` means over 999 dB). `S--` means the reading is
unsupported, and `S?` means it is unavailable. When there is room, the bar
next to the value shows the instantaneous radio level from -54 to +60 dB
relative to S9; dashes indicate an unavailable reading. This depends on the
radio and backend calibration and is distinct from the audio tone level.

The RF frequency uses dots as thousands separators and hides the last Hz
digit without rounding: 28049100 Hz appears as `28.049.10`. It does not
calculate any RIT/XIT offsets or split TX frequency. If the frequency read
fails, it shows `RF ?` and reports the error.

With `--rigctld`, transmission uses `send_morse`, not `aplay`; CW/CWR mode,
full break-in, and Hamlib support for reading KEYSPD, sending, waiting for and
stopping CW are required. Speed is set on the radio, not by received WPM; do
not change it during a message. Text is queued in chunks of at most 25
characters; longer words may have a pause in the middle. Displayed text
indicates characters queued, not confirmation that they have already been
transmitted. The end of each chunk is estimated from keyer speed and checked
with `wait_morse`; this estimate does not guarantee completion if the radio's
actual timing differs. Reception remains suspended during transmission.

CAT stopping on interruption or error is **best-effort**: if CAT or rigctld
does not respond, the radio may continue transmitting text already queued.
The Hamlib wait command can delay stopping; use the radio's physical controls
if necessary. Check mode, frequency, connections and an appropriate load
before enabling transmission. This integration has not been verified on a real
IC-7300.

To send audio from another source, use raw mono S16_LE PCM at the rate set by
`--rate`, for example:

```console
arecord -q -t raw -f S16_LE -c 1 -r 8000 | ./target/release/cwvista --stdin
```

With `--stdin`, the program exits at end of stream. WAV and other formats with
headers must be converted to raw PCM before use.

## Optional correction with Ollama

Install Ollama and start the local server if it is not already running:

```console
ollama serve
```

With the server running, download the model in another terminal:

```console
ollama pull qwen2.5:0.5b
```

Then, from the project directory:

```console
./target/release/cwvista --frequency 600 --status --ollama
```

The server must be running at `127.0.0.1:11434` (start it with `ollama serve`
if necessary). `--ollama-model NAME` selects another installed model;
`--ollama-port N` changes the local port. Requests remain local and do not use
proxies. Before starting reception, cwvista checks that Ollama is reachable
and that the selected model is installed; otherwise it exits with an error
without downloading the model.

For example, to use a different model, download it first:

```console
ollama pull qwen2.5:7b
```

Then start cwvista from the project directory:

```console
./target/release/cwvista --frequency 600 --status --ollama --ollama-model qwen2.5:7b
```

Replace the name in `--ollama-model` to choose another model. All requests use
`temperature: 0`, `top_p: 0.1`, `repeat_penalty: 1.2` and a 2048-token context
to leave room for the prompt; Qwen3 thinking mode is also disabled. Larger
models require more memory and may be slower: if they cannot keep up, the
queue may fill.

The system prompt is in `ollama-prompt.md` in the current directory. You can
edit it without recompiling: it is read at startup with `--ollama`. To use
another file or start from another directory, specify
`--ollama-prompt /path/to/prompt.md`. A missing or empty file causes an
explicit error.

To inspect calls without interfering with the screen, enable logging:

```console
./target/release/cwvista --frequency 600 --status --ollama --ollama-debug ollama-debug.log
```

In another terminal, from the same directory:

```console
tail -f ollama-debug.log
```

The file contains only the text sent to Ollama and the returned text, even
when the response is rejected. Errors are reported on the terminal. The file
is updated after each string and appended to if it already exists; a new file
is created with user-only permissions. An existing file keeps its permissions.
The log can contain received text: protect it and delete it when no longer
needed. Failure to open or write the log terminates the program. If Ollama
returns an incomplete or invalid response, the original window text is
preserved, a warning is shown, and decoding continues.

Text appears immediately. Ollama receives overlapping windows of 25–40
characters: normally a window is sent at around 32 characters, preferably at
a word boundary, and roughly half the text is retained for the next window.
A word without spaces can be split at the 40-character limit. After two
seconds of inactivity, or at end of stream, a shorter block is also sent and
the window is closed. The overlapping portion remains pending and is corrected
by the next window before being emitted; redirected text can therefore be
delayed. Overlap provides context but does not guarantee callsign
reconstruction.

A separate worker sends requests without normally blocking audio. If the queue
fills, the program reports the problem and exits. If Ollama is unreachable or
returns an error, the original text is preserved and the next request retries
automatically. When stdout is not the terminal shared with stderr, text is
written only after correction to allow redirection.

On the terminal, blocks awaiting correction are light yellow; after a response,
changed or added words turn bright cyan and unchanged words return to their
normal color. Redirected output contains no color codes.

The `AI` dot is green during a request and returns to gray when it finishes.
If Ollama is unreachable, returns an error, or provides an incomplete or
invalid response, it turns red until the next request and the original text is
preserved. With redirected stdout, `--status` writes `AI: elaborazione` to
stderr for each request.

The model may incorrectly change words, callsigns and numbers: check the
result, especially for important radio data. The prompt describes amateur
radio CW messages and asks the model to preserve callsigns, reports and
abbreviations such as CQ, RST, QTH, QSO and 73 without expanding them. The
first use may take longer while the model loads. The prompt also asks it to
convert the abbreviated CW report `5NN` to `599`.

## Architecture

The program uses threads and channels to separate capture, decoding, display
and potentially slow operations:

1. **Capture and decoder** — `src/main.rs` starts `arecord` or reads PCM from
   stdin; `src/decoder.rs` detects the tone using Goertzel, adaptive thresholds
   and optional noise reduction. The decoder interprets pulses and gaps,
   estimates WPM and sends decoded characters to the output queue.
2. **Level and interface** — a separate thread receives tone measurements and
   updates level, peak and history. `src/terminal.rs` manages the screen,
   RX/TX text, indicators and transmission console; without a shared terminal,
   text is emitted to stdout without a graphical interface.
3. **Optional correction** — `src/correction.rs` sends text windows to the
   local Ollama server through a separate worker. Responses are validated and
   aligned with received portions; incomplete or invalid responses leave the
   original text unchanged.
4. **Optional callsigns** — `src/callsign.rs` downloads and maintains the CTY
   cache in a separate thread; the screen uses the database to recognize and
   show received callsigns.
5. **Commands and transmission** — `src/tuning.rs` handles the keyboard and
   history; `src/transmit.rs` generates audio Morse. With Hamlib, `src/rig.rs`
   communicates with `rigctld` over TCP for radio frequency, S-meter and
   keyer. RX decoding is suspended during TX.

Some queues are bounded: if Ollama cannot keep up and its queue fills, the
program reports the error and stops.

## Tests

```console
cargo test
```

If the Rust components `rustfmt` and `clippy` are installed, you can also run:

```console
cargo fmt --check
```

```console
cargo clippy --all-targets -- -D warnings
```

## Developer notes

Pushing a tag beginning with `v`, such as `v1.0.0`, triggers the GitHub Actions
release workflow. It runs the tests, builds a Linux x86-64 binary on Ubuntu
22.04, and creates a GitHub release with generated release notes, a tarball
and its SHA-256 checksum. The archive includes the executable, Ollama prompt,
README and license; the binary requires glibc 2.35 or later.

For example, after committing the changes to release:

```console
git tag v1.0.0
git push origin v1.0.0
```

Run the extracted executable from the archive directory to use its bundled
`ollama-prompt.md` by default.

