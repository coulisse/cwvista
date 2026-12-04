![](media/logo.png)
![License](https://img.shields.io/badge/license-MIT-blue)
![rust](https://img.shields.io/badge/language-Rust-orange)

# cwvista

**cwvista** is a Linux terminal program that **reads Morse code (CW) from audio
and shows it as text, live**. It can also send Morse, either as an audio tone or
through a radio. It is written in Rust and derived from cWizard.

## At a glance

- **Decode CW** from your sound card (or from raw audio on stdin), with a level
  bar, an audio graph and an estimated speed (WPM).
- **Transmit CW**: type in the terminal and press Enter. It plays a tone, or
  keys a radio through Hamlib.
- **Callsigns** (optional): highlights callsigns and shows country, zones and
  coordinates.
- **AI correction** (optional): a local [Ollama](https://ollama.com/) model
  fixes decoding errors. Only the decoded *text* is sent, never audio, and
  nothing leaves your computer.

Everything optional is off by default. If Ollama is not available, cwvista
prints a warning and keeps working without it.

## Install

You need Linux, a terminal with colors, and Rust (Cargo).

```console
sudo apt install alsa-utils      # arecord / aplay (Debian/Ubuntu)
cargo build --release
```

Optional extras:

| Feature | What you need |
| --- | --- |
| Callsigns | Internet on first use (downloads the CTY database) |
| AI correction | Ollama running locally, with a model installed |
| Radio control | Hamlib (`rigctld`) connected to your radio |

## Quick start

```console
./target/release/cwvista --frequency 600 --status
```

Set `--frequency` to the pitch of the CW tone you hear. Stop with Ctrl-C.

- The default audio input is used. List devices with `arecord -L` and pick one
  with `--device NAME`.
- `--status` shows the level bar and the speed above the text.
- A new line starts after two seconds of silence, and after a word that
  normally ends a turn (`K`, `KN`, `AR`, `SK`). Display only.
- To save the text, redirect it: `cwvista --status > received.txt`.
- `cwvista --help` lists every option.

### Useful keys

| Key | Action |
| --- | --- |
| Page Up / Page Down | Tone frequency +10 / -10 Hz |
| Ctrl+N | Noise-reduction filter on/off (off at startup) |
| Enter | Send the text typed in the TX line |

## Options

| Option | Meaning | Default |
| --- | --- | --- |
| `-h`, `--help` | Show help | |
| `--config PATH` | Read options from a TOML file (use it alone) | |
| `--device NAME` | ALSA input device | `default` |
| `--output-device NAME` | ALSA output device (transmit tone) | `default` |
| `--stdin` | Read raw audio from stdin instead of `arecord` | off |
| `--rate HZ` | Sample rate, 8000 to 192000 | `8000` |
| `--frequency HZ` | Tone frequency, 100 to rate/4 | `600` |
| `--threshold N` | Minimum signal level, 0.0001 to 1 | `0.01` |
| `--wpm N` | Starting speed guess, 5 to 60 | `20` |
| `--status` | Show frequency, filter, level and WPM | off |
| `--callsigns` | Highlight callsigns, show country data | off |
| `--mycallsign CALL` | Your callsign (shown in the status bar, excluded from recognition) | |
| `--rigctld IP:PORT` | Use a radio through Hamlib | off |
| `--ollama` | Enable AI correction | off |
| `--ollama-model NAME` | Ollama model | `qwen2.5:0.5b` |
| `--ollama-port N` | Ollama port | `11434` |
| `--ollama-prompt FILE` | Prompt file | `./ollama-prompt.md` |
| `--ollama-debug FILE` | Log requests and answers (needs `--ollama`) | off |

The other `--ollama-*` options only set parameters; `--ollama` turns the
feature on.

### Examples

```console
# callsigns, with your own excluded
./target/release/cwvista --status --callsigns --mycallsign IZ1ABC

# choose device, tone, threshold and speed
./target/release/cwvista --device hw:1,0 --frequency 700 --threshold 0.02 --wpm 25 --status

# read raw audio from another program and save the text
arecord -q -t raw -f S16_LE -c 1 -r 8000 | ./target/release/cwvista --stdin --status > received.txt
```

Raw audio must be mono, 16-bit little-endian PCM at the `--rate` sample rate.
Convert WAV and other formats first. With `--stdin` the program exits at the
end of the stream.

## Configuration file

Instead of repeating options, put them in a TOML file. Keys are the long option
names without `--`; flags are `true` or `false`; omitted keys use the defaults.

```toml
device = "default"
frequency = 600
status = true
callsigns = true
mycallsign = "IZ1ABC"
rigctld = "127.0.0.1:4532"
ollama = true
ollama-model = "qwen2.5:7b"
```

Start with:

```console
./target/release/cwvista --config cwvista.toml
```

`--config` cannot be combined with other arguments. Unknown keys and invalid
values are rejected. Relative paths are relative to the current directory.

## Reading the screen

On start-up, in an interactive terminal, a short animation keys "CWVISTA" in
Morse, in plain ASCII and with sound (a tone at `--frequency` played with
`aplay` on `--output-device`, if available), then stays visible for one second
before the screen appears.

- **Level bar**: tone level from -60 to 0 dB, with a magenta peak marker. It
  also shows the frequency, filter and WPM.
- **AUDIO graph**: recent tone level over about 6 seconds (hidden on small
  terminals). Its dot is green when a tone is detected within 25 Hz of
  `--frequency`, yellow with an arrow when a tone is detected but off frequency (`↑` raise
  the frequency, `↓` lower it),
  red while transmitting and gray otherwise.
- **AI dot**: green during an Ollama request, red on error, gray when idle.

### Tuning tips

- Set `--frequency` close to the received tone: the detector is selective.
- Raise `--threshold` if noise is decoded as letters.
- Turn on the noise filter (Ctrl+N) for noisy bands. It may still decode noise
  or miss weak signals, and it does not remove interference on the same
  frequency.
- 8000 Hz is the recommended sample rate for CW.

## Callsign recognition

`--callsigns` highlights plausible callsigns in green and lists the three most
recent ones below the status, with country (DXCC), continent, CQ/ITU zones,
approximate coordinates and UTC offset.

- The CTY database is downloaded in the background to
  `${XDG_CACHE_HOME:-$HOME/.cache}/cwcli/cty_wt_mod.dat` and refreshed when it
  is a week old. If a download fails, the old copy is kept and the screen shows
  an error. Decoding is never blocked.
- The data comes from the prefix, so it is not necessarily where the station
  really is.
- The check looks at the format and the prefix only. **It does not prove that
  a callsign exists or is active.**
- It needs stdout and stderr on the same terminal; otherwise it is disabled
  with a warning.

## Transmitting Morse

Type in the TX line and press Enter (up to 512 characters, converted to
uppercase). Backspace deletes, the left/right arrows move the cursor, and
up/down recall earlier messages. Unsupported characters are reported before
sending. You can prepare the next message while one is being sent.

Screen commands (press Enter; they are not transmitted):

| Command | Action |
| --- | --- |
| `/CLEAR` | Clear the RX/TX text |
| `/CLEAR CALLS` | Clear the recent callsigns |
| `/CLEAR AUDIO` | Clear the audio graph |
| `/REDRAW` | Redraw the screen |
| `/HELP` | Show this list |

To send a text that starts with `/`, double the slash: `//P` sends `/P`.

### Macros (F1 to F12)

Pre-written messages go in a `[macros]` table of the config file, keys `f1` to
`f12`. `{MYCALL}` is replaced by your `mycallsign`:

```toml
mycallsign = "IZ1ABC"

[macros]
f1 = "CQ CQ DE {MYCALL} {MYCALL} K"
f2 = "{MYCALL}"
f3 = "UR RST 599 599 BK"
f4 = "TNX FER QSO 73 DE {MYCALL} SK"
```

Pressing a function key **inserts the text in the TX line** at the cursor. It
does not transmit: check or edit it, then press Enter. You can combine
several keys or add typed text. A key with no macro shows a message. Macros
are checked at startup: an invalid key, an unsupported character or `{MYCALL}`
without `mycallsign` stops cwvista with an error. Put the `[macros]` table
after all the other keys of the file. Macros need `--config`. Some terminals
or desktops capture some function keys (F1 for help, F10 for the menu, F11 for
full screen).

**Without a radio**, `aplay` plays a tone at the current frequency on
`--output-device`. The speed follows the last received WPM (or `--wpm`). This
only produces audio: it does not control PTT.

**Transmitted text** appears in pink in the RX/TX area. The whole message is
shown as soon as you press Enter, and the character being sent is shown in
bold, deeper pink; it moves along the text as the transmission proceeds.
Transmission starts immediately, even if the AI is still working on received
text; the corrections are applied to the screen later.

**Esc** stops the transmission in progress (with a radio it also sends
`stop_morse`, so the keyer is emptied). cwvista keeps running and goes back to
receiving. Without a transmission, Esc clears the text typed in the transmit
bar.

**While transmitting**, reception is paused, so anything received in the
meantime is lost. Transmit is unavailable with `--stdin` or redirected output.

### Radio with Hamlib

Install Hamlib (`sudo apt install libhamlib-utils`) and find your radio model
with `rigctl -l`. Start `rigctld` in one terminal, for example for an IC-7300:

```console
rigctld -m 3073 -r /dev/ttyUSB0 -s 19200 -T 127.0.0.1
```

Then, in another terminal:

```console
./target/release/cwvista --rigctld 127.0.0.1:4532 --status
```

The status bar then shows the radio frequency (`RF`), the audio `Tone`, and
the S-meter (`S.`, refreshed about once a second). `S--` means the radio does
not support it and `S?` means the reading is unavailable. The frequency drops
the last Hz digit: 28049100 Hz is shown as `28.049.10`. RIT/XIT and split are
not taken into account.

With `--rigctld`, text is sent with the radio's own keyer instead of `aplay`:

- The radio must be in CW/CWR mode with full break-in, and Hamlib must support
  the needed keyer commands.
- The speed is the one set on the radio. Do not change it during a message.
- The message is sent to the radio's keyer in chunks of at most 25
  characters (the IC-7300 buffer holds about 30). After each chunk the program
  waits for the keyer to finish, with a short gap of 4 dots between words. The
  screen shows each character when the keyer reaches it.
- If CAT or `rigctld` stops responding, the radio may keep sending text that
  is already queued. Keep the radio's physical controls within reach and check
  mode, frequency and load before transmitting.
- `rigctld` does not authenticate clients: do not expose it to untrusted
  networks.
- This integration has not been verified on a real IC-7300.

#### Troubleshooting: USB drops when transmitting

If the radio disappears from the computer as soon as you transmit (`rigctld`
times out and `/dev/serial/by-id/` loses the radio) and only a power cycle or
a reboot brings it back, the kernel log shows something like:

```text
usb usb1-port4: disabled by hub (EMI?), re-enabling...
cp210x ttyUSB0: cp210x converter now disconnected
usb 1-4: Device not responding to setup address
```

This is radio-frequency interference from the transmitter getting into the USB
cable or the computer, not a bug in cwvista: a program cannot make the kernel
disable a USB port. It was seen with the IC-7300 at full power and solved by
**reducing the transmit power**. If you need more power, put ferrite chokes on
the USB cable (near the radio) and on the coax, keep the antenna and cables
away from the computer, and use a short shielded USB cable plugged directly
into the computer, without a hub. To recover without rebooting, switch the
radio off, unplug and replug the USB cable, then restart `rigctld`.

