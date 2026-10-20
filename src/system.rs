#[cfg(windows)]
use std::{sync::mpsc, thread};
use std::{sync::{Mutex, OnceLock}, time::{Duration, Instant}};
use unicode_normalization::UnicodeNormalization;

const MEDIA_CACHE_AGE: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, Default)]
pub struct VolumeStatus {
    pub level: u32,
    pub muted: bool,
    pub available: bool,
    pub error: String,
}

#[derive(Clone, Debug, Default)]
pub struct MediaStatus {
    pub title: String,
    pub artist: String,
    pub status: String,
    pub available: bool,
    pub error: String,
}

static MEDIA_CACHE: OnceLock<Mutex<Option<(Instant, MediaStatus)>>> = OnceLock::new();

pub fn volume_status() -> VolumeStatus {
    #[cfg(windows)]
    {
        return windows_volume_status().unwrap_or_else(|error| VolumeStatus {
            error: error.to_string(),
            ..VolumeStatus::default()
        });
    }
    #[cfg(not(windows))]
    VolumeStatus { error: "volume status is only implemented for Windows".into(), ..VolumeStatus::default() }
}

pub fn media_status() -> MediaStatus {
    #[cfg(windows)]
    {
        return windows_media_status_with_timeout();
    }
    #[cfg(not(windows))]
    MediaStatus { error: "media status is only implemented for Windows".into(), ..MediaStatus::default() }
}

pub fn volume_display_lines(status: &VolumeStatus) -> Vec<String> {
    if !status.available {
        return vec!["VOLUME".into(), "UNAVAILABLE".into(), status.error.chars().take(16).collect()];
    }
    let filled = ((status.level as f64 / 10.0).round_ties_even() as usize).min(10);
    vec!["VOLUME".into(), format!("[{}{}]", "#".repeat(filled), "-".repeat(10 - filled)), if status.muted { "MUTED".into() } else { format!("{}%", status.level) }]
}

pub fn media_display_lines(status: &MediaStatus) -> Vec<String> {
    if !status.available {
        return vec!["MEDIA".into(), "UNAVAILABLE".into(), status.error.chars().take(16).collect()];
    }
    if !media_has_track(status) {
        return vec![format!("MEDIA {}", playback_label(&status.status)).trim().chars().take(16).collect(), "No media".into()];
    }
    let title = clean_media_text(&status.title);
    let artist = clean_media_text(&status.artist);
    let (title, artist) = if !artist.is_empty() {
        (if title.is_empty() { "No title".into() } else { title }, artist)
    } else if let Some((left, right)) = [" - ", " – ", " — ", " | "].iter().find_map(|separator| {
        title.split_once(separator).map(|(left, right)| (left.trim().to_owned(), right.trim().to_owned()))
    }).filter(|(left, right)| !left.is_empty() && !right.is_empty()) {
        (right, left)
    } else {
        (if title.is_empty() { "No title".into() } else { title }, String::new())
    };
    let mut lines = vec![format!("MEDIA {}", playback_label(&status.status)).trim().chars().take(16).collect()];
    if !title.is_empty() { lines.push(oled_line(&title)); }
    if !artist.is_empty() { lines.push(oled_line(&artist)); }
    lines.truncate(4);
    lines
}

pub fn media_has_track(status: &MediaStatus) -> bool {
    if !status.available { return false; }
    let title = clean_media_text(&status.title).to_ascii_lowercase();
    let artist = clean_media_text(&status.artist).to_ascii_lowercase();
    !matches!(title.as_str(), "" | "no session" | "no title") || !artist.is_empty()
}

fn clean_media_text(value: &str) -> String {
    value.nfkd().filter(|character| character.is_ascii()).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

fn oled_line(value: &str) -> String {
    let cleaned = clean_media_text(value);
    if cleaned.chars().count() <= 16 { cleaned } else { format!("{}.", cleaned.chars().take(15).collect::<String>()) }
}

fn playback_label(value: &str) -> String {
    match value.trim().rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "0" | "closed" => "CLOSED".into(),
        "1" | "opened" => "OPEN".into(),
        "2" | "changing" => "LOAD".into(),
        "3" | "stopped" => "STOP".into(),
        "4" | "playing" => "PLAY".into(),
        "5" | "paused" => "PAUSE".into(),
        value => value.to_ascii_uppercase().chars().take(8).collect(),
    }
}

#[cfg(windows)]
struct ComUninitializer(bool);

#[cfg(windows)]
impl Drop for ComUninitializer {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize(); }
        }
    }
}

#[cfg(windows)]
fn initialize_com() -> ComUninitializer {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    ComUninitializer(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() })
}

#[cfg(windows)]
fn windows_volume_status() -> windows::core::Result<VolumeStatus> {
    use windows::Win32::Media::Audio::{
        eConsole, eRender, Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator, MMDeviceEnumerator,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

    let _com = initialize_com();
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
        let level = ((volume.GetMasterVolumeLevelScalar()? as f64) * 100.0).round_ties_even().clamp(0.0, 100.0) as u32;
        let muted = volume.GetMute()?.as_bool();
        Ok(VolumeStatus { level, muted, available: true, error: String::new() })
    }
}

#[cfg(windows)]
fn windows_media_status_with_timeout() -> MediaStatus {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let result = windows_media_status_with_retry().map_err(|error| error.to_string());
        let _ = sender.send(result);
    });

    match receiver.recv_timeout(Duration::from_millis(2200)) {
        Ok(Ok(status)) => status,
        Ok(Err(error)) => MediaStatus { error, ..MediaStatus::default() },
        Err(mpsc::RecvTimeoutError::Timeout) => MediaStatus {
            error: "media status timed out".into(),
            ..MediaStatus::default()
        },
        Err(mpsc::RecvTimeoutError::Disconnected) => MediaStatus {
            error: "media status worker failed".into(),
            ..MediaStatus::default()
        },
    }
}

#[cfg(windows)]
fn windows_media_status_with_retry() -> windows::core::Result<MediaStatus> {
    let mut last_status = MediaStatus {
        title: "No session".into(),
        status: "Stopped".into(),
        available: true,
        ..MediaStatus::default()
    };

    for attempt in 0..7 {
        last_status = windows_media_status_once()?;
        if media_has_track(&last_status) {
            cache_media_status(&last_status);
            return Ok(last_status);
        }
        if attempt >= 2 {
            if let Some(cached) = cached_media_status() {
                return Ok(cached);
            }
        }
        if attempt < 6 {
            thread::sleep(Duration::from_millis(200));
        }
    }

    Ok(cached_media_status().unwrap_or(last_status))
}

fn cache_media_status(status: &MediaStatus) {
    if media_has_track(status) {
        if let Ok(mut cache) = MEDIA_CACHE.get_or_init(|| Mutex::new(None)).lock() {
            *cache = Some((Instant::now(), status.clone()));
        }
    }
}

fn cached_media_status() -> Option<MediaStatus> {
    MEDIA_CACHE.get_or_init(|| Mutex::new(None)).lock().ok()?.as_ref()
        .filter(|(timestamp, _)| timestamp.elapsed() <= MEDIA_CACHE_AGE)
        .map(|(_, status)| status.clone())
}

#[cfg(windows)]
fn windows_media_status_once() -> windows::core::Result<MediaStatus> {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as SessionManager;

    let _com = initialize_com();
    let manager = SessionManager::RequestAsync()?.join()?;
    let session = match manager.GetCurrentSession() {
        Ok(session) => session,
        Err(error) if error.code().0 as u32 == 0x80004003 => {
            return Ok(MediaStatus {
                title: "No session".into(),
                status: "Stopped".into(),
                available: true,
                ..MediaStatus::default()
            });
        }
        Err(error) => return Err(error),
    };
    let properties = session.TryGetMediaPropertiesAsync()?.join()?;
    let playback = session.GetPlaybackInfo()?.PlaybackStatus()?;
    let status = format!("{playback:?}");
    Ok(MediaStatus {
        title: properties.Title()?.to_string(),
        artist: properties.Artist()?.to_string(),
        status,
        available: true,
        error: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_and_media_lines_match_oled_limits() {
        assert_eq!(volume_display_lines(&VolumeStatus { level: 55, muted: false, available: true, error: String::new() }), vec!["VOLUME", "[######----]", "55%"]);
        assert_eq!(volume_display_lines(&VolumeStatus { level: 45, muted: false, available: true, error: String::new() })[1], "[####------]");
        let media = MediaStatus { title: "Artist - A Very Long Song Title".into(), status: "Playing".into(), available: true, ..MediaStatus::default() };
        assert_eq!(media_display_lines(&media), vec!["MEDIA PLAY", "A Very Long Son.", "Artist"]);
    }

    #[test]
    fn unavailable_system_status_is_explicit() {
        assert_eq!(volume_display_lines(&VolumeStatus { error: "device missing".into(), ..VolumeStatus::default() })[1], "UNAVAILABLE");
    }

    #[test]
    fn media_text_is_normalized_to_ascii() {
        assert_eq!(clean_media_text("Beyoncé – déjà vu"), "Beyonce deja vu");
    }
}
