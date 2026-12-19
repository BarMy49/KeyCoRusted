# KeyCoRusted — KeyCo desktop app and firmware

A Windows desktop app for configuring and using a Raspberry Pi Pico macropad with 12 keys, a rotary encoder with push button, and a 128 × 32 OLED display. The app is called **KeyCo**; the executable is `keycorusted.exe`.

The project has two parts that work together:

- **Desktop app** (Rust + Slint): receives physical input events, runs Windows actions, and updates the Pico display, talking newline-delimited JSON over USB serial at 115200 baud.
- **Pico firmware** (MicroPython, in [firmware/](firmware)): scans the 3 × 4 key matrix and the encoder, drives the SSD1306 OLED, speaks the serial protocol, draws the boot screen, and includes built-in games (Cube Escape and Horse Run) reached by holding Key 1.

Desktop configuration files stay on the PC; the app sends the Pico individual commands and does not flash firmware itself.

## Contents

- [Features](#features)
- [Requirements](#requirements)
- [Build and run](#build-and-run)
- [Connect your Pico](#connect-your-pico)
- [Firmware](#firmware)
- [Everyday use](#everyday-use)
- [Action reference](#action-reference)
- [Display and splash](#display-and-splash)
- [Discord integration](#discord-integration)
- [Command-line options](#command-line-options)
- [Configuration and backups](#configuration-and-backups)
- [Troubleshooting](#troubleshooting)
- [Architecture and source guide](#architecture-and-source-guide)
- [Serial protocol](#serial-protocol)
- [Development and verification](#development-and-verification)
- [License](#license)

## Features

- MicroPython Pico firmware: key matrix and encoder scanning, OLED text/image/clear commands, a boot screen, health pings, and a built-in games mode (hold Key 1).
- Separate mappings for key press/release, encoder clockwise/counter-clockwise, and encoder button press/release: 28 event slots in total.
- **Keys and macro** actions built in a step editor: a chain of numbered steps (press keys, type text, wait, show on screen, clear screen) added from a list, with no script typing needed. Older hotkey mappings open as one-step macros.
- Volume/media controls, persistent toggles with their own screen response for each state, and Discord voice actions.
- Discord mute, deafen and other voice settings through an OAuth2 sign-in, with the confirmed state shown on the OLED as text or your own on/off pictures.
- Per-action OLED text, images, volume bars, current-media information and Discord status. Volume, media and Discord actions have a fixed screen response.
- Static, large clock, date and time (with seconds as a line, dots or both, and an optional blinking colon), text-clock, and custom-template idle splash screens, drawn for the 0.91" 128 × 32 OLED.
- The app window and the keypad screen in English or Polish, and a chosen date format. Both follow the Windows settings by default, and more languages are easy to add.
- A resizable window whose device panel and action list scale with its size.
- Device preview, assigned-action list, and Activity Log.
- Remembered serial port, optional connect/reconnect and minimized startup, and a system tray icon. File pickers run off the UI thread, so a slow picker cannot hang the window.
- Ordered action execution, interruptible waits, bounded queues, atomic configuration writes, and recovery after serial errors.

## Requirements

### To use the app

- Windows; other operating systems are not supported by this project.
- A Pico running this project's firmware from [firmware/](firmware) (device `keyco`, protocol version `1`). Copy the files to the Pico with a MicroPython tool such as Thonny or `mpremote`.
- A USB **data** cable and an available serial COM port. `COM3` is an example, not a required port number.
- A writable configuration directory. Avoid putting a portable installation in a protected directory unless you use `--data-dir`.
- Standard Windows Consolas or Courier New font files for desktop-rendered OLED previews and splash screens.
- The Discord desktop client and a Discord application client ID only if you use Discord integration. Voice RPC has additional access restrictions.

The hardware is a 3 × 4 key matrix, a rotary encoder with push button, and an SSD1306 128 × 32 display. GPIO assignments live in [firmware/config.py](firmware/config.py): matrix rows 18/17/16, columns 22/21/20/19, encoder 26/27/28, and OLED SDA/SCL 2/3. Change them there if your wiring differs.

### To build from source

- Rust and Cargo using a current stable Windows MSVC toolchain. Rust/Cargo 1.97.0 were used during the documented verification; this is not a declared minimum supported version.
- Visual Studio Build Tools with **Desktop development with C++** and a Windows SDK, including the linker and resource compiler used for the embedded icon.
- PowerShell for the commands below. Run them from the repository root.
- Python 3 for the firmware contract tests; it is not required to run the desktop app.

## Build and run

Build the optimized executable:

```powershell
cargo build --release --locked
.\target\release\keycorusted.exe
```

Run from source, optionally selecting a port:

```powershell
cargo run --locked
cargo run --locked -- --port COM3
```

Use an isolated configuration directory while experimenting:

```powershell
cargo run --locked -- --data-dir target/test-profile
```

For a portable installation, copy the release executable to a writable folder outside this repository's `target` directory. Copy your configuration files and referenced action images if you want to retain your mappings. There is no installer or release-download location specified here.

**Configuration location matters:** an executable inside the original repository's `target` directory uses that repository root for configuration, including release builds. An executable outside that directory defaults to its own folder. `--data-dir` overrides either behavior. See [Configuration and backups](#configuration-and-backups).

## Connect your Pico

1. Connect the Pico using a USB data cable and let Windows enumerate its serial port.
2. Close any serial monitor, Thonny, terminal, test harness, or second app instance holding the same port. Only one program can own the COM port at a time.
3. Start KeyCo. Select the Pico's port in **Port**, using the refresh button if needed. Check Windows Device Manager if you are unsure which port belongs to the Pico.
4. Click **Connect**. If **Connect on start** is enabled, the app also attempts connection at startup and retries failed connections.
5. Read the status text and Activity Log. An open port with **waiting for firmware** is not yet a confirmed responsive device. Valid firmware traffic, such as pong, establishes responsiveness.
6. Configure an event and save it. Start with a harmless display-only action before assigning shortcuts.

When no port is selected or remembered, automatic detection chooses a single unambiguous USB device with Raspberry Pi vendor ID `2E8A`; it does not arbitrarily choose COM1. With multiple candidate devices, select the correct port yourself.

### Firmware information versus connection health

Firmware emits `hello` with hardware metadata only at device startup, so the app has no device details page. A connection opened later still receives events and pong responses without that message.

The desktop sends only commands the firmware implements. A new device feature needs both sides: the firmware command and the desktop code that uses it.

## Firmware

The Pico runs the MicroPython firmware in [firmware/](firmware). Copy every file and the `secret/` folder to the Pico's root (for example with Thonny or `mpremote`). `main.py` starts on power-up.

**Inputs**
- Scans the 3 × 4 key matrix with 30 ms debounce and sends `key` events with `down`/`up` for keys 1–12.
- Reads the rotary encoder by quadrature state and sends `cw`/`ccw` steps once per detent. `ENCODER_DETENT_STATES` and `ENCODER_REVERSE` in `config.py` adapt it to encoders that count twice per click or turn the wrong way. The push button sends `button_down`/`button_up`.

**Display**
- Drives the 0.91" SSD1306 128 × 32 OLED over I²C at 400 kHz. It retries writes, recovers a stuck bus by clocking it free, and re-initializes the display every 3 seconds while it is missing.
- Updates only the part of the screen that changed, which keeps frequent splash refreshes light on the bus.
- Draws a **KEYCO / USB READY** boot screen at start-up and again when the desktop disconnects.
- Handles three display modes from the desktop: `text` (up to four 16-character lines, wrapped), `image` (a full 512-byte frame, base64-encoded) and `clear`. Each command is answered with an `ack` or an `error`.

**Connection**
- Sends a `hello` with the device name, protocol version, display state and pin layout at start-up.
- Answers `ping` with `pong`, so the desktop can tell a live device from a merely open port.
- Reports unknown commands and display failures as `error` messages instead of stopping.

**Built-in games**
Holding **Key 1 for 700 ms** switches the Pico into games mode, sends `mode: secret`, and pauses desktop actions; holding Key 1 again returns to normal mode and the boot screen. In the menu, tap Key 1 to pick a game and press Key 2 to start it.
- **Horse Run**: jump over trees (hold for a higher jump) and stay low under birds. It speeds up as the score rises and keeps a high score for the session.
- **Cube Escape**: flip the cube between the top and bottom of the screen to dodge oncoming blocks, with the same rising speed and session high score.

**Configuration**
[firmware/config.py](firmware/config.py) holds the pins, I²C speed and retries, debounce and loop timing, encoder settings, and the games-mode hold time and keys.

## Everyday use

### Assign an action

1. Click a key or encoder control in the device preview, or select its event in the action editor. Press and release are separate mappings.
2. Choose a response and enter its settings. For **Keys and macro**, build the steps in the **Add a step** box: choose the step type, fill it in (for keys, pick each key and click **Add key**), and click **Add step**. Use the arrows on a step to reorder it and ✕ to remove it.
3. Optionally select display feedback and enter text or an image path. Volume, media and Discord actions show their own status instead, and toggles have a screen response for each state.

The window can be resized and maximized (minimum 960 × 560). The keys and OLED preview grow with the window height, and the assigned-action list widens with it.
4. Click **Save** and check the Activity Log for the completed save result. **Clear** removes the selected event's assignment after a successful write.
5. Use the physical control to verify the saved mapping. The assigned-action list lets you select existing mappings for editing.

**Test** runs the current editor action without saving its assignment. It can immediately type, send shortcuts, change volume/media, or issue a Discord request. Focus a safe target first; clicking Test may itself change foreground focus. For a persistent toggle, Test evaluates its current editor state rather than performing the physical event's saved-state transition. Verify ON/OFF alternation with the actual mapped control.

An action kind of `disabled` can still carry display feedback; it means no keyboard action, not necessarily no OLED update. With no action and no display feedback, saving removes the assignment.

### Startup, reconnect, and tray

- **Connect on start** controls startup connection and automatic reconnection after failures. A remembered port is saved when this setting is enabled.
- **Start minimized**, or `--minimized`, hides the app to its tray icon when tray creation succeeds. If the tray is unavailable, the window is shown instead.
- **Language and date** sets the language (English or Polski) of the app window and the keypad screen, and the date format used on the keypad: every splash mode, and the volume, media and Discord status text. **Windows setting** follows the Windows display language and short date format, and the picker shows what that is today. They are saved as `screen_language` and `date_format` in `settings.json`. The activity log stays in English.
- To add a language, follow the steps at the top of `src/i18n.rs`: the keypad words and Rust-side window text are tables there, and the window's own text is translated in `translations/<code>/LC_MESSAGES/keycorusted.po` (a test lists any window text the Polish file is missing).
- Closing the window normally hides it while the engine continues running. Use tray **Show** to reopen it and **Quit** to stop actions, disconnect, and exit. Without a tray, closing the window exits.
- These settings do not install Windows logon autostart. Launch the executable yourself or manage startup separately.

### Ordering and game mode

Actions use a single FIFO worker: a macro finishes before the next queued action starts. Long waits can therefore delay later shortcuts. There are at most 256 pending action jobs; overload rejects new work and reports it in the log. Encoder movement can repeat an action, with a maximum of 32 steps from one received movement event.

Disconnecting, entering firmware game mode, a device reset detected through hello, or exiting cancels pending work. Macro waits and text execution check cancellation; hotkey cleanup attempts to release keys even after failures.

Hold **Key 1 for approximately 700 ms** to enter the existing built-in game mode; hold it to return to normal mode. Desktop actions and display commands pause while the firmware runs its games. A short Key 1 tap is intentionally deferred until release plus a short grace period so the game-mode gesture is not executed as an ordinary shortcut. Attaching while a game is already running may look unresponsive until normal-mode traffic resumes.

## Action reference

### Action kinds

| Kind | Value or behavior |
| --- | --- |
| `disabled` | No keyboard action; optional display feedback still works. |
| `macro` | **Keys and macro** in the app: a chain of steps. Pick a step type (press keys, type text, wait, show on screen, clear screen), fill it in and press **Add step**; for keys, pick each key from the list and press **Add key**. Steps can be moved up, down or removed. It is saved as a script using the commands below. |
| `hotkey` | A single key or combination, for example `ctrl+shift+s`. Older mappings keep working and open in the step editor as one **Press keys** step; saving them stores a macro. |
| `volume` | `volume_up`, `volume_down`, or `volume_mute`. Defaults to volume feedback when no explicit display kind is selected: a speaker icon with more sound waves as the volume rises (crossed out when muted), the percentage and a level bar. |
| `media` | `media_play_pause`, `media_next`, `media_previous`, or `media_stop`. Defaults to current-media feedback: a play, pause or stop symbol with the track title and artist, or a crossed-out note when nothing is playing. |
| `toggle` | Alternates saved ON/OFF state and executes the corresponding branch, then shows the screen response chosen for the new state. |
| `discord` | A supported Discord voice command; requires a working, permitted RPC session. |

### Hotkeys and key names

Key names are case-insensitive. Separate combination members with `+`, commas, or whitespace: `CTRL + shift,s` and `ctrl+shift+s` are equivalent. A hotkey accepts 1–16 keys, pressed in order and released in reverse order. There is no macro command for keeping a key held across later script lines.

| Group | Supported names |
| --- | --- |
| Letters and digits | `a`–`z`, `0`–`9` |
| Function keys | `f1`–`f24` |
| Modifiers | `ctrl` / `control`, `shift`, `alt`, `win` / `meta` / `command` |
| Editing | `enter` / `return`, `esc` / `escape`, `space`, `tab`, `backspace`, `delete`, `insert` |
| Navigation | `home`, `end`, `pageup`, `pagedown`, `left`, `right`, `up`, `down` |
| Other | `printscreen`, `pause`, `capslock`, `menu` |
| Numpad | `numpad0`–`numpad9`, `add`, `subtract`, `multiply`, `divide`, `decimal` |
| Volume/media | All values listed for the `volume` and `media` action kinds |
| Browser | `browser_back`, `browser_forward`, `browser_refresh` |

Use the `text` macro command for literal punctuation or prose rather than guessing unsupported key names. Shortcut handling depends on the focused application and Windows keyboard/input context.

### Macro language

Each nonempty line contains a command and optional argument. A colon or the first whitespace separates them. Blank lines and lines starting with `#` are ignored. Command names are case-insensitive. The entire macro is validated before any instruction executes.

| Command | Aliases | Argument |
| --- | --- | --- |
| `hotkey` | `combo` | A key combination such as `ctrl+s`. |
| `key` | `press`, `function`, `volume`, `media` | One supported key name, such as `f13` or `media_play_pause`. |
| `text` | `type` | Literal text; argument-edge whitespace is trimmed by the parser. |
| `display` | `oled`, `screen` | OLED text, with `\|` or literal `\n` separating lines. |
| `clear_display` | `clear_oled`, `clear_screen` | No argument; sends a blank text update. |
| `sleep` | `wait`, `delay` | Delay in milliseconds, or a number ending in `ms` or `s`. |

Example macro, including real keyboard effects:

```text
# Focus a safe editor before triggering this macro
hotkey: ctrl+s
sleep: 150ms
text: Saved from KeyCo
key: enter
display: SAVED | READY
```

A harmless first-test macro:

```text
display: HELLO PICO | DESKTOP READY
sleep: 500ms
clear_display
```

`sleep: 100` means 100 ms; `sleep: 0.5s` means 500 ms. Delays must be finite and between zero and 24 hours. A script is limited to 64 KiB and 1,024 executable instructions. Unsupported commands, invalid key names, and invalid delays reject the macro rather than partially running it. These macros do not provide shell commands, arbitrary program execution, loops, or variables.

### Toggles

The first physical activation from the default OFF state saves ON and runs `action_on`; the next saves OFF and runs `action_off`. Each branch accepts a bare hotkey, a single macro command, or a multiline script prefixed with `macro:`. For example:

```text
macro:
hotkey: ctrl+shift+m
display: MODE ON
```

An OFF branch could be `display: MODE OFF`. Each state has its own screen response (**Screen response when on/off** in the editor, `display_on`/`display_off` with `display_on_value`/`display_off_value` in JSON): any display kind, such as text, an image or the volume bar. A toggle has no separate display response. Older files with `image_on` and `image_off` keep working: those pictures are used when no per-state response is set. Stored state is a desktop preference, not proof of another application's actual state: changes made outside the macropad can cause ordinary toggles to diverge. A failed branch does not roll back external side effects already performed.

## Display and splash

### Per-action feedback

| Display kind | Behavior |
| --- | --- |
| `none` | No explicit feedback; volume/media actions still have their default status display. |
| `text` | Up to four visible lines of 16 printable ASCII characters. Longer text wraps within that limit; unsupported characters become `?`. |
| `image` | Converts the selected desktop image into the Pico's monochrome 128 × 32 buffer. |
| `volume_bar` | Reads current Windows master volume/mute status and renders a bar. |
| `media_info` | Reads Windows media-session title/artist/playback status; availability depends on the media app. |
| `discord_status` | Shows the Discord mute/deafen state (or the changed voice setting) once Discord confirms it. Needs the Discord sign-in. |

Text accepts real newlines, literal `\n`, or `|` separators when there are no real newlines. Action text supports `{volume}` and `{mute}` substitutions; unavailable volume becomes `?`. These are not splash-template placeholders.

The action image picker offers PNG, GIF, PPM/PGM, JPEG, and BMP. Images are sampled to the full display dimensions and thresholded to monochrome, not uploaded in their original file format. Use a 128 × 32 high-contrast image to avoid unwanted stretching. Decoder limits are 8,192 pixels per dimension and 64 MiB allocation. Relative action-image paths resolve from the process working directory, not automatically from the configuration directory; absolute paths are safer for portable setups.

OLED preview shows the desktop's intended content. Firmware acknowledgements and errors in Activity Log are the confirmation of device handling; a preview alone is not a hardware readback.

### Idle splash modes

| Mode | Content |
| --- | --- |
| `static` | Previously converted image stored in `splash.bin`. |
| `clock` | Large `HH:MM` across the whole 0.91" screen, with a bar along the bottom that fills over each minute. Use `date_time` or `custom` to show the date. |
| `date_time` | Big `HH:MM`, the seconds in a lit badge on the right, a line under the time that fills over each minute, and a date strip such as `SAT 19.12.2026` with two dots that close in on it as the minute passes. **Seconds shown as** picks the line, the dots or both; **Blinking colon** makes the colon blink each second. |
| `custom` | Your own template, such as `{time}\n{date}`, rendered with configurable font, spacing and alignment. A saved `text` mode from older versions opens as `custom`. |

Choose a mode, set idle timeout and refresh interval in seconds, then click **Save splash settings**. Saving also requests a preview. **Preview** uses the engine's currently saved/applied splash settings, so save edited fields first. Static **Load image...** selects a PNG, converts and saves its buffer, and attempts to show it when connected. It does not replace the Pico's firmware boot image.

Intervals and idle timeouts are clamped to 0.2–86,400 seconds. Custom mode allows 8–24 px fonts, 0–8 px line spacing, and `left` or `center` alignment; larger text may leave room for fewer lines. Dynamic modes refresh after idle activation; static mode does not need repeated updates. Device input and action display updates affect the idle timer.

Custom template placeholders use the computer's local time, in the keypad language and date format from Settings:

| Placeholder | Format/example |
| --- | --- |
| `{time}` | `14:30:05` |
| `{time_short}` | `14:30` |
| `{date}` | `22.10.2026` |
| `{date_short}` | The date without its year, such as `22.10` |
| `{weekday}` | Weekday name, such as `Thursday` or `Czwartek` |
| `{weekday_short}` | Short weekday name, such as `Thu` or `Czw` |
| `{month}` | Short month name, such as `Oct` or `Paź` |

Example template:

```text
{time_short} | {date} | {weekday}
```

Use `|`, real newlines, or literal `\n` for separate lines. Templates retain unknown placeholders literally and are limited to four lines, each truncated to 16 characters. `{title}`, `{artist}`, and `{volume}` are not supported custom-splash substitutions.

## Discord integration

1. Run the Discord desktop client.
2. Enter your Discord application's **Client ID** and enable **Rich Presence**.
3. Select whether volume, media, and toggle information may appear in your presence.
4. Press Enter in the client-ID field or click **Apply settings**. Check Activity Log for IPC or RPC errors.

### Mute, deafen and other voice actions

Discord only lets an app read or change voice settings after you sign it in with OAuth2:

1. In the [Discord Developer Portal](https://discord.com/developers/applications), open your application and go to **OAuth2**.
2. Under **Redirects**, add `http://localhost` and save. Discord refuses the sign-in when the app has no redirect, even though none is visited.
3. Copy the **Client Secret**. Paste it into **Client secret** under Settings and click **Apply settings**.
4. Discord shows an authorization prompt. Click **Authorize**. You have two minutes.

The Activity Log says `Discord sign-in complete` once it works. The app saves the sign-in in `discord_token.json` next to `settings.json` and renews it on its own, so you only authorize once. Discord grants these voice scopes to the application's owner and to team members or app testers you add in the portal; other accounts are refused.

Keep the client secret and `discord_token.json` private: they are stored as plain text in the data directory.

Discord puts voice settings changed by an app back as they were when the app disconnects, for example when you quit KeyCoRusted.

**Showing the result.** A `discord` action's default display response is `discord_status`. After Discord confirms the change, the OLED shows a status screen: a microphone or headphones icon, crossed out when it is off, next to a large `MUTED`, `DEAFENED` or `UNMUTED` (or the setting a non-mute action changed) and a detail line. Volume actions show the percentage with a level bar. The screen then returns to the splash after the idle timeout. While a mute or deafen key uses this display, a mute or deafen you change in Discord itself is shown the same way.

**Custom pictures.** For mute, deafen and the other on/off Discord actions, set **Screen response** to **Custom images**: one picture for the on state (muted, deafened) and one for the off state. When the new state has a picture, the OLED shows it instead of the status screen. Leave a field empty to keep the status screen for that state. Use 128 × 32 high-contrast artwork, as for other images.

Rich Presence can share activity information with Discord. Disable it if you do not want that information published. It is separate from Windows media and volume controls, which do not require Discord.

Supported `discord` action values:

| Values | Purpose |
| --- | --- |
| `discord-mute`, `discord-deafen` | Toggle microphone mute or deafen. |
| `discord-agc`, `discord-echo`, `discord-noise` | Toggle automatic gain control, echo cancellation, or noise suppression. |
| `discord-qos`, `discord-silence` | Toggle QoS or silence warning. |
| `discord-ptt` | Switch between push-to-talk and voice activity. |
| `discord-volume-up`, `discord-volume-down` | Adjust Discord input volume in steps of 5, bounded to 0–100. |
| `discord-output-up`, `discord-output-down` | Adjust Discord output volume in steps of 5, bounded to 0–200. |

Voice actions need the sign-in above. They require known voice settings, report rejected requests, and update their toggle state from confirmed responses rather than assuming success. A working Rich Presence connection does not prove that voice RPC is authorized.

## Command-line options

```powershell
.\target\release\keycorusted.exe --help
.\target\release\keycorusted.exe --port COM3 --data-dir C:\KeypadProfile
.\target\release\keycorusted.exe --actions C:\KeypadProfile\alternate-actions.json
.\target\release\keycorusted.exe --minimized
```

| Option | Meaning |
| --- | --- |
| `--port <PORT>` | Override the remembered initial port. Does not enable connection if **Connect on start** is disabled. |
| `-m`, `--minimized` | Start hidden to the tray if available. A saved minimized setting also applies; there is no CLI force-visible override. |
| `--actions <PATH>` | Override only the action-file path; settings and splash stay in the data directory. |
| `--data-dir <PATH>` | Override the directory for settings, default actions, splash configuration, buffer, and profile lock. |
| `-h`, `--help` | Print supported CLI arguments. |

Quote paths containing spaces. Relative CLI paths resolve from the process working directory. For `cargo run`, put application arguments after `--`.

## Configuration and backups

### Location and files

Without `--data-dir`, the app checks its executable location against the original compile-time repository's `target` directory. Inside that directory it uses the repository root; elsewhere it uses the executable's parent directory. This is independent of debug versus release mode. An explicit data directory is the most predictable choice when moving executables.

| File | Purpose |
| --- | --- |
| `settings.json` | Startup/connection preferences and Discord presence settings, including the client secret. |
| `discord_token.json` | Saved Discord sign-in for voice actions. Delete it to force a new authorization. |
| `actions.json` | Versioned event-to-action mappings and persistent toggle state. |
| `splash_config.json` | Idle mode, timing, template, and text rendering settings. |
| `splash.bin` | Exactly 512 bytes of converted monochrome display data, not a PNG or JSON file. |
| `.keycorusted.lock` | Exclusive directory lock; its presence alone does not mean an instance is running. |

The app locks the data directory and, when different, the custom action file's parent directory. Two instances cannot share these directories concurrently. Separate profiles still cannot open the same physical COM port simultaneously.

Missing configuration uses defaults: connect on start enabled, minimized startup disabled, Discord disabled, empty mappings unless eligible legacy files exist, and a static splash mode with two-second timing. No static image is created unless one is loaded.

The following examples contain generic values, not personal configuration. Edit files only while the app is closed; live external-file reloading is not provided.

### settings.json

```json
{
  "start_minimized": false,
  "port": "COM3",
  "connect_on_start": true,
  "presence": {
    "enabled": false,
    "client_id": "",
    "client_secret": "",
    "show_volume": true,
    "show_media": true,
    "show_toggles": true
  },
  "screen_language": "system",
  "date_format": "system"
}
```

### actions.json

```json
{
  "version": 1,
  "actions": {
    "key:1:down": {
      "kind": "macro",
      "value": "display: HELLO PICO\nsleep: 250ms\ndisplay: READY",
      "display": "none",
      "display_value": ""
    },
    "key:2:down": {
      "kind": "hotkey",
      "value": "ctrl+s",
      "display": "text",
      "display_value": "SAVED"
    },
    "key:3:down": {
      "kind": "toggle",
      "value": "",
      "display": "none",
      "display_value": "",
      "state": false,
      "action_on": "display: MODE ON",
      "action_off": "display: MODE OFF",
      "image_on": "",
      "image_off": ""
    },
    "encoder:cw": {
      "kind": "volume",
      "value": "volume_up",
      "display": "volume_bar",
      "display_value": ""
    },
    "encoder:ccw": {
      "kind": "volume",
      "value": "volume_down",
      "display": "volume_bar",
      "display_value": ""
    },
    "encoder:button_down": {
      "kind": "media",
      "value": "media_play_pause",
      "display": "media_info",
      "display_value": ""
    }
  }
}
```

Event IDs are `key:1:down` through `key:12:down`, their `:up` counterparts, `encoder:cw`, `encoder:ccw`, `encoder:button_down`, and `encoder:button_up`. Action fields omitted from JSON use defaults; toggle/Discord state fields are persisted where applicable. Keep the versioned object shape above when authoring new files. The loader also accepts the older bare event-map shape.

### splash_config.json

```json
{
  "mode": "custom",
  "interval": 2.0,
  "idle_timeout": 5.0,
  "template": "{time_short} | {date} | {weekday}",
  "font_size": 8,
  "alignment": "center",
  "line_spacing": 0,
  "seconds_style": "both",
  "blink_colon": false
}
```

### Backup, migration, and recovery

Exit through tray **Quit**, then copy the configuration files and any referenced action images to a backup folder. `.keycorusted.lock` does not contain mappings and is not needed in a backup. To restore, close the app and copy your backed-up files into the intended profile. Update absolute image paths when moving machines.

If `actions.json` is absent, the app can migrate `bindings.json` and `display_rules.json` from the action file's directory. It preserves those sources and does not automatically write a migrated action file just by loading it. Explicitly empty `actions.json` mappings do not trigger legacy migration; subsequent successful action changes save the current versioned format.

JSON configuration must be an object and is limited to 4 MiB per file. Action maps are limited to 128 entries and 128-byte event IDs; action text fields have additional 64 KiB limits. Invalid configuration is reported and preserved rather than silently overwritten. Defaults shown after a read failure do not mean the original file has been repaired.

To recover from a malformed or incompatible file:

1. Quit the app and back up the affected file before changing it.
2. Correct its JSON/types, or move it aside to allow defaults. For actions, also account for any legacy files that could be migrated when the primary file is absent.
3. Restart and verify the intended profile and mappings before using shortcuts.

Successful writes use a synchronized temporary file and atomic replacement. Failed action writes preserve the previous in-memory mapping. Permission errors, disk errors, unsupported versions, and an invalid original file remain visible failures, not successful saves.

## Troubleshooting

| Symptom | Checks and next steps |
| --- | --- |
| Pico port is missing | Use a USB data cable, check Device Manager and the device's normal firmware state, then refresh the port list. Do not assume it must be COM3. |
| Access denied / port already in use | Close serial monitors, Thonny, another app instance, or a live test. Disconnect/Quit the owning app before retrying. |
| Connected but waiting for firmware | An open port is not proof of responsive firmware. Check the selected device, game mode, Activity Log, and cable/device state. A missing boot hello alone is harmless if pong/events arrive. |
| Metadata says not detected, but keys work | Boot metadata was missed on a late connection. The protocol has no fresh metadata query; no firmware change is required. |
| Windows serial timeout or firmware JSON error | Check the cable/USB connection and competing tools. The desktop uses separate read/write timeouts and starts a fresh line on reconnect. Reconnect and inspect subsequent errors; do not repeatedly send unsupported commands. |
| Actions pause or display stops in a game | Expected firmware behavior. Hold Key 1 to return to normal mode. |
| Short Key 1 tap feels delayed | Its press/release actions are deferred to distinguish the long-hold game gesture. |
| Macro or encoder actions lag | Earlier FIFO work, especially waits, must finish first. Shorten macros; check for queue-overload messages. Disconnecting cancels queued work. |
| Hotkey/text affects the wrong window or does nothing | Check foreground focus, target shortcuts/layout, and Windows integrity levels. Normal-privilege input may not reach elevated apps; prefer a non-elevated target instead of running the whole app as administrator by default. |
| OLED unavailable / display ACK timeout | Check firmware-reported display errors and actual hardware. Preview is not readback; do not infer success from the preview alone. |
| Image missing after moving the app | Restore referenced files and correct absolute paths or working-directory-dependent relative paths. Splash uses its stored binary, while action images are loaded by path. |
| Text/splash rendering fails | Check the log for missing supported Windows fonts or invalid images. Use high-contrast 128 × 32 artwork and valid decoding limits. |
| Media says no session/unavailable | Start playback in an app that exposes Windows media-session information. No active session is different from an actual access/service failure. |
| Discord presence works but voice actions fail | Add the client secret and authorize the app in Discord. `invalid_client` means a wrong secret; a refused authorization means the account is not the app's owner, a team member or an app tester. A message about `redirect_uri` means `http://localhost` is missing from the portal's OAuth2 Redirects. |
| Save fails or settings revert | Check profile permissions, original JSON validity, free disk space, and the completed save result. The app restores confirmed state after a failed settings write. |
| Another-instance/profile-lock error | Quit the existing instance. A stale lock filename itself does not hold the OS lock; do not delete files from an active profile as a workaround. |
| Window closes but process remains | Expected tray operation. Use Show to reopen it or Quit to exit. For unexpected minimized startup, quit, back up settings, and set `start_minimized` to `false`. |

When reporting a problem, include the app/build version or revision, Windows version, launch command and configuration directory, COM port, exact Activity Log error, and steps to reproduce. Redact private macro text, image paths, and presence information. A normal-mode reconnect is a useful first check; firmware flashing is not a desktop troubleshooting step in this guide.

## Architecture and source guide

```mermaid
flowchart LR
    UI[Slint UI and native tray] -->|commands| Engine[Device engine]
    Engine -->|bounded notifications| UI
    Engine <-->|JSON lines over serial| Pico[Pico firmware]
    Engine -->|FIFO work| Worker[Cancellable action worker]
    Worker -->|keyboard input| Windows[Windows applications]
    Worker -->|display/completion results| Engine
    Engine --> Status[Windows audio/media status worker]
    Status -->|generation-tagged results| Engine
    Engine <--> Discord[Optional Discord IPC]
    UI --> Storage[Atomic configuration storage]
    Engine --> Storage
```

The engine exclusively owns the serial transport and device/game state. UI properties change on the UI thread. Action and status results carry sequence identifiers so stale work cannot replace a newer session's content. The keyboard context belongs to the action worker. Pending display updates coalesce to the newest content while one acknowledgement is outstanding.

| Source | Responsibility |
| --- | --- |
| [src/main.rs](src/main.rs), [src/gui.rs](src/gui.rs) | CLI entry, startup failures, callbacks, persistence results, previews, tray, and event-loop lifecycle. |
| [src/ui/main_window.slint](src/ui/main_window.slint), [build.rs](build.rs) | Layout/bindings/timers and compile-time UI/icon resources. |
| [src/engine.rs](src/engine.rs) | Connection lifecycle, input dispatch, FIFO scheduling, display/splash state, and integration orchestration. |
| [src/transport.rs](src/transport.rs), [src/protocol.rs](src/protocol.rs) | Timed serial I/O, reconnect framing, JSON line decoding, event validation, and wire payloads. |
| [src/actions.rs](src/actions.rs), [src/execution.rs](src/execution.rs) | Action model/parser, hotkeys, keyboard cleanup, cancellation, and worker ownership. |
| [src/events.rs](src/events.rs) | Bounded UI queue, state compaction, and notification consumption. |
| [src/store.rs](src/store.rs), [src/storage.rs](src/storage.rs) | Configuration paths, action migration, atomic writes, rollback, and directory locks. |
| [src/splash.rs](src/splash.rs), [src/system.rs](src/system.rs) | Templates/images/fonts, clock and date-time splash drawing, and Windows audio/media queries. |
| [src/i18n.rs](src/i18n.rs), [translations/](translations) | Languages: keypad screen words, Rust-side window text, Windows language and date-format lookup, and the window's `.po` translations. |
| [src/discord.rs](src/discord.rs) | Discord IPC framing, handshake, OAuth2 sign-in and token renewal, pending requests, errors, and confirmed voice state. |
| [src/engine_tests.rs](src/engine_tests.rs), [tests/firmware_contract.py](tests/firmware_contract.py) | Fault injection, optional soaks, and tests that the desktop and firmware agree on the protocol. |
| [firmware/main.py](firmware/main.py), [firmware/protocol.py](firmware/protocol.py) | Firmware main loop, Key 1 hold for game mode, and the serial protocol. |
| [firmware/inputs.py](firmware/inputs.py), [firmware/display_control.py](firmware/display_control.py), [firmware/ssd1306.py](firmware/ssd1306.py), [firmware/config.py](firmware/config.py) | Key matrix and encoder scanning, display commands and boot screen, OLED driver, and pin configuration. |
| [firmware/secret/](firmware/secret) | Built-in games mode: Cube Escape and Horse Run. |

Important bounds include one action worker, 256 queued jobs, one active status query plus its newest pending request, 1,024 UI notifications, 4,096 bytes per serial line, one outstanding display update plus its newest replacement, and 64 pending Discord requests. UI backlog compaction is reported. These are reliability controls, not a guarantee against every OS, device, or external-service failure.

## Serial protocol

The firmware and the desktop share this protocol, and [tests/firmware_contract.py](tests/firmware_contract.py) checks that they agree. Desktop files such as `actions.json` remain on the PC; the Pico receives only individual supported commands. When adding a command, add it to the firmware and the desktop together.

### Transport and health

- USB serial, 115200 baud, default 8 data bits/no parity/1 stop bit, no flow control.
- One JSON **object** per newline-terminated frame. Opening a connection writes a newline to terminate an incomplete prior frame before ping.
- Reads use a 5 ms polling timeout; writes temporarily use 500 ms and restore read timing afterward. Windows serial flush is deliberately not used because it is not bounded by write timeouts.
- Ping is normally about once per second; probing backs off to at most 30 seconds while waiting for firmware. Failed open/read/write connections retry after about five seconds when automatic reconnection is enabled.
- Malformed/unsupported incoming messages are logged and cannot trigger actions or prove health. Oversized lines are discarded through their newline, not parsed from a retained suffix.
- Secret/game mode suspends desktop commands until normal-mode traffic returns.

### Desktop commands

Ping; firmware replies with a pong object:

```json
{"type":"ping"}
```

Display text; firmware replies with an acknowledgement or display error:

```json
{"type":"display","mode":"text","lines":["HELLO PICO","READY"],"clear":true}
```

Clear the display, supported by the firmware (the macro's clear command instead uses a blank text update):

```json
{"type":"display","mode":"clear"}
```

Restore the firmware's boot display on a normal disconnect; there is **no disconnect acknowledgement**:

```json
{"type":"disconnect"}
```

An image command uses `type` = `display`, `mode` = `image`, `encoding` = `base64`, and `data` containing Base64 of exactly 512 decoded bytes. Pixel `(x, y)` is bit `y & 7` in byte `x + (y / 8) * 128`, using integer division. The payload is not an image-file header or JSON configuration blob.

Display ACKs contain `type` = `ack`, `command` = `display`, and a `result` object. They have no request IDs. The desktop serializes display requests, keeps only the latest pending replacement, and discards pending work after a five-second ACK timeout.

### Firmware events

| Type | Relevant fields/meaning |
| --- | --- |
| `hello` | Boot-only `device`, `protocol`, `display`, `matrix`, and `encoder` metadata; expected identity `keyco` (older firmware's `pico-keypad` is still accepted), protocol `1`. |
| `pong` | Response to ping; sufficient for a late connection to establish responsiveness. |
| `key` | `key` 1–12, `event` `down`/`up`; firmware also includes matrix position/pin information. |
| `encoder` | `event` `turn` with signed `delta` and `position`, or `button_down`/`button_up` with button state. |
| `mode` | `state` `secret` or `normal`; controls desktop action/display suspension. |
| `ack` | Display command completion and its result object. |
| `error` | `where` and `message`, for example a display or serial-receive error. |

Real command/event examples are maintained in [tests/fixtures/firmware_protocol.json](tests/fixtures/firmware_protocol.json). There is no fresh-metadata query, action upload, or game-control protocol extension implemented by this desktop.

## Development and verification

### Normal checks

These commands do not run the opt-in live/long-running tests:

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo test --release --locked --all-targets
python -B tests/firmware_contract.py
cargo build --release --locked
```

The Rust suite uses fake keyboard/serial components and a Slint testing backend. The Python tests execute selected firmware definitions with fake hardware; they do not import the startup loop, write bytecode, or require a Pico.

Dependency review, if `cargo-audit` is installed:

```powershell
cargo audit
```

Keep `Cargo.lock` and use `--locked` for repeatable builds. Slint, slint-build, and the exact Slint testing-backend version must be updated together. Add focused regressions for protocol, scheduling, and persistence changes; keep hardware tests opt-in. When the protocol changes, update the firmware, the desktop and the contract tests in the same change.

### Optional checks — run deliberately

**Simulated soak, bounded example:**

```powershell
$env:KEYCORUSTED_SOAK_SECONDS = '30'
cargo test --locked simulated_reliability_soak -- --ignored --nocapture
Remove-Item Env:KEYCORUSTED_SOAK_SECONDS
```

Without that duration override, the simulation runs for **two hours**. It uses fake serial and display-only macros, exercises cancellation/reconnect faults, and does not inject keyboard input. Stop it with Ctrl+C; a stopped run is not a full-duration pass.

**Native Windows status read:**

```powershell
cargo test --locked native_windows_status_queries -- --ignored --nocapture
```

This reads the current Windows audio/media services without changing their state.

**Live Pico protocol check, bounded example:** first close the desktop and every other holder of the Pico's port.

```powershell
$env:KEYCORUSTED_LIVE_PORT = 'COM3'
$env:KEYCORUSTED_LIVE_SECONDS = '60'
cargo test --locked live_protocol_soak -- --ignored --nocapture
Remove-Item Env:KEYCORUSTED_LIVE_SECONDS
Remove-Item Env:KEYCORUSTED_LIVE_PORT
```

Without the seconds override, the live test runs for **one hour**. It uses temporary empty mappings, alternates text and full images on the Pico, and fails on serial/firmware/ACK errors. It records observed physical key/encoder/game coverage separately and does not execute PC shortcuts. Normal completion requests the boot display and releases the port; forced termination is not guaranteed to restore the screen.

**Real desktop lifecycle check:**

```powershell
$env:KEYCORUSTED_LIVE_PORT = 'COM3'
cargo test --locked gui::tests::live_desktop_connection_lifecycle -- --ignored --exact --nocapture
Remove-Item Env:KEYCORUSTED_LIVE_PORT
```

This requires an available Windows desktop, opens/hides an isolated test window, and checks ten connect/display/hide/show/disconnect cycles using display-only actions. It is not visual inspection of every widget or a test of arbitrary keyboard injection. Do not run live checks simultaneously or while another app holds the same COM port.

## License

KeyCoRusted, both the desktop app and the firmware, is licensed under the [Apache License 2.0](LICENSE). You may use it, change it and share your own versions, including commercially, as long as you:

- keep the [LICENSE](LICENSE) and [NOTICE](NOTICE) files,
- say that your version is based on KeyCoRusted and link to <https://github.com/BarMy49/KeyCoRusted>, and
- mark the files you changed.
